//! The proxy for updating other software: found in Windows or entered by hand, handed to every package
//! manager in the way it understands, and tried out before it is relied on.
//!
//! WinGet takes no proxy that asks for a password, and a password on a command line can be read by other
//! programs. So a proxy with a sign-in is reached through a small relay of RID's own on this computer,
//! which adds the sign-in and lives only as long as the work at hand.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use windows::Win32::Foundation::{GlobalFree, HGLOBAL};
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_AUTO_DETECT_TYPE_DHCP, WINHTTP_AUTO_DETECT_TYPE_DNS_A, WINHTTP_AUTOPROXY_AUTO_DETECT, WINHTTP_AUTOPROXY_CONFIG_URL,
    WINHTTP_AUTOPROXY_OPTIONS, WINHTTP_CURRENT_USER_IE_PROXY_CONFIG, WINHTTP_PROXY_INFO, WinHttpCloseHandle, WinHttpGetIEProxyConfigForCurrentUser,
    WinHttpGetProxyForUrl, WinHttpOpen, WinHttpSetTimeouts,
};
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

use crate::updates;

/* What can be wrong, as codes the window puts in words; details follow on the next line. */
pub const INCOMPLETE: &str = "proxy-incomplete";
/// Nothing answers at the proxy's address.
pub const UNREACHABLE: &str = "proxy-unreachable";
/// It wants a user name and password, or other ones.
pub const REFUSED: &str = "proxy-refused";
/// The proxy answers, but nothing can be reached through it.
pub const NO_INTERNET: &str = "proxy-no-internet";

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// RID sets nothing; package managers do as they are configured.
    Off,
    /// The one set in Windows.
    #[default]
    Auto,
    Manual,
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Settings {
    pub mode: Mode,
    pub host: String,
    pub port: u16,
    pub username: String,
}

/// An HTTP proxy.
#[derive(Clone, PartialEq, Eq)]
pub struct Server {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
}

impl Server {
    /// `http://host:port` reaches command lines, so only what a host name or an address is made of may pass.
    fn new(host: &str, port: u16, username: &str, password: &str) -> Option<Server> {
        let host = host.trim().trim_start_matches('[').trim_end_matches(']');
        let plain = host.chars().all(|c| c.is_ascii_alphanumeric() || ".-_:".contains(c)) && !host.starts_with('-');
        (plain && !host.is_empty() && host.len() <= 253 && port > 0)
            .then(|| Server { host: host.into(), port, username: username.trim().into(), password: password.into() })
    }

    /// `host:port`, `http://host:port`.
    fn parse(text: &str) -> Option<Server> {
        let text = text.trim();
        let text = text.strip_prefix("http://").unwrap_or(text).trim_end_matches('/');
        let (host, port) = text.rsplit_once(':')?;
        Server::new(host, port.parse().ok()?, "", "")
    }

    /// Without the sign-in.
    pub fn address(&self) -> String {
        if self.host.contains(':') { format!("[{}]:{}", self.host, self.port) } else { format!("{}:{}", self.host, self.port) }
    }

    fn url(&self) -> String {
        format!("http://{}", self.address())
    }

    fn for_ureq(&self) -> Option<ureq::Proxy> {
        let mut proxy = ureq::Proxy::builder(ureq::ProxyProtocol::Http).host(&self.host).port(self.port);
        if !self.username.is_empty() {
            proxy = proxy.username(&self.username).password(&self.password);
        }
        proxy.build().ok()
    }
}

/// How the package managers get to the internet during one piece of work. Dropping it ends the relay.
#[derive(Default)]
pub struct Route {
    /// `http://host:port`, never with a sign-in.
    url: Option<String>,
    server: Option<Server>,
    /// Entered by hand: goes before what a package manager has in its own settings.
    manual: bool,
    /// Addresses that are reached directly, separated by commas.
    direct: String,
    /// WinGet may be told a proxy on its command line.
    winget: bool,
    scoop: Option<ScoopConfig>,
    _relay: Option<Relay>,
}

/// What the administrator helper is told of a route.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Via {
    pub url: String,
    pub manual: bool,
}

const LOCAL: &str = "localhost,127.0.0.1,::1";

impl Route {
    pub fn open(settings: &Settings, password: &str) -> Result<Route, String> {
        match settings.mode {
            Mode::Off => Ok(Route::default()),
            Mode::Auto => Ok(system().map_or_else(Route::default, |found| Route {
                url: Some(found.server.url()),
                server: Some(found.server),
                direct: [LOCAL, &found.direct].join(",").trim_end_matches(',').into(),
                ..Route::default()
            })),
            Mode::Manual => {
                let server = Server::new(&settings.host, settings.port, &settings.username, password).ok_or(INCOMPLETE)?;
                let relay = if server.username.is_empty() { None } else { Some(Relay::start(server.clone()).map_err(|e| e.to_string())?) };
                let url = relay.as_ref().map_or_else(|| server.url(), |r| format!("http://127.0.0.1:{}", r.port));
                Ok(Route { _relay: relay, server: Some(server), winget: winget_state() == WingetProxy::Allowed, ..Route::by_hand(url) })
            }
        }
    }

    /// The helper's end of a route the window has opened.
    pub fn through(via: Option<&Via>) -> Result<Route, String> {
        let Some(via) = via else { return Ok(Route::default()) };
        // Checked again: what arrives here ends up on the command line of an elevated program.
        let server = Server::parse(&via.url).ok_or(INCOMPLETE)?;
        Ok(if via.manual { Route::by_hand(server.url()) } else { Route { url: Some(server.url()), direct: LOCAL.into(), ..Route::default() } })
    }

    fn by_hand(url: String) -> Route {
        let scoop = ScoopConfig::with_proxy(url.trim_start_matches("http://"));
        Route { url: Some(url), manual: true, direct: LOCAL.into(), scoop, ..Route::default() }
    }

    pub fn via(&self) -> Option<Via> {
        self.url.clone().map(|url| Via { url, manual: self.manual })
    }

    /// Where the traffic goes, for display.
    pub fn address(&self) -> Option<String> {
        self.server.as_ref().map(Server::address)
    }

    /// Whether WinGet goes through this proxy. One set in Windows it finds by itself.
    pub fn covers_winget(&self) -> bool {
        self.url.is_none() || !self.manual || self.winget
    }

    /// Environment for a package manager's process.
    pub fn env(&self) -> Vec<(String, OsString)> {
        let Some(url) = &self.url else { return Vec::new() };
        let direct = match std::env::var("NO_PROXY") {
            Ok(own) if !own.trim().is_empty() => format!("{},{own}", self.direct),
            _ => self.direct.clone(),
        };
        let mut out: Vec<(String, OsString)> = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"].iter().map(|name| (name.to_string(), url.into())).collect();
        out.push(("NO_PROXY".into(), direct.into()));
        if self.manual {
            // These go before a proxy in the tools' own settings files.
            out.extend(["npm_config_proxy", "npm_config_https_proxy", "PIP_PROXY", "CARGO_HTTP_PROXY"].iter().map(|name| (name.to_string(), url.into())));
        }
        if let Some(scoop) = &self.scoop {
            out.push(("XDG_CONFIG_HOME".into(), scoop.0.clone().into()));
        }
        out
    }

    /// What to add to a WinGet command line.
    pub fn winget_arguments(&self) -> Vec<&str> {
        match &self.url {
            Some(url) if self.manual && self.winget => vec!["--proxy", url],
            _ => Vec::new(),
        }
    }

    /// The same for Chocolatey, which reads no environment for this.
    pub fn choco_arguments(&self) -> String {
        self.url.as_ref().map_or(String::new(), |url| format!(" --proxy={url}"))
    }

    /// For the questions RID asks itself.
    pub fn agent(&self, timeout: Duration) -> ureq::Agent {
        let mut config = ureq::Agent::config_builder().timeout_global(Some(timeout)).http_status_as_error(false);
        if let Some(server) = &self.server {
            config = config.proxy(server.for_ureq());
        }
        config.build().new_agent()
    }
}

/// Scoop knows a proxy only from its settings file. It gets a copy of the user's with the proxy in it, for
/// the time of the work; the user's own stays as it is.
struct ScoopConfig(PathBuf);

impl ScoopConfig {
    fn with_proxy(address: &str) -> Option<ScoopConfig> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        updates::scoop_shim()?;
        let home = updates::env_dir("XDG_CONFIG_HOME").or_else(|| updates::env_dir("USERPROFILE").map(|p| p.join(".config")))?;
        let own = fs::read_to_string(home.join("scoop").join("config.json")).unwrap_or_default();
        let mut config: BTreeMap<String, Value> = serde_json::from_str(own.trim_start_matches('\u{feff}')).unwrap_or_default();
        config.insert("proxy".into(), address.into());
        let dir = std::env::temp_dir().join(format!("rid-scoop-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(dir.join("scoop")).ok()?;
        let made = ScoopConfig(dir);
        fs::write(made.0.join("scoop").join("config.json"), serde_json::to_vec(&config).ok()?).ok()?;
        Some(made)
    }
}

impl Drop for ScoopConfig {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("scoop").join("config.json"));
        let _ = fs::remove_dir(self.0.join("scoop"));
        let _ = fs::remove_dir(&self.0);
    }
}

// ---------------------------------------------------------------------------------------------------
// The proxy set in Windows.

#[derive(Clone)]
pub struct Found {
    pub server: Server,
    direct: String,
}

/// The proxy set in Windows: by address, by a script, or offered by the network. Looking for the last two can
/// take seconds, so an answer is kept for a minute.
pub fn system() -> Option<Found> {
    static KNOWN: Mutex<Option<(String, Instant, Option<Found>)>> = Mutex::new(None);
    let config = ie_config();
    let key = format!("{config:?}");
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((for_config, at, found)) = &*known
        && *for_config == key
        && at.elapsed() < Duration::from_secs(60)
    {
        return found.clone();
    }
    let found = config.script.as_deref().and_then(|url| by_script(Some(url))).or_else(|| by_address(&config)).or_else(|| {
        if config.detect { by_script(None) } else { None }
    });
    *known = Some((key, Instant::now(), found.clone()));
    found
}

#[derive(Debug, Default)]
struct IeConfig {
    detect: bool,
    script: Option<String>,
    proxy: Option<String>,
    bypass: Option<String>,
}

/// A string Windows allocated, which is freed here.
fn take(text: PWSTR) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: a terminated string from WinHTTP, allocated with GlobalAlloc and not used after this.
    unsafe {
        let out = text.to_string().ok();
        let _ = GlobalFree(Some(HGLOBAL(text.0.cast())));
        out.filter(|t| !t.trim().is_empty())
    }
}

fn ie_config() -> IeConfig {
    let mut raw = WINHTTP_CURRENT_USER_IE_PROXY_CONFIG::default();
    // SAFETY: `raw` is valid for writing; its strings are taken over by `take`.
    if unsafe { WinHttpGetIEProxyConfigForCurrentUser(&mut raw) }.is_err() {
        return IeConfig::default();
    }
    IeConfig { detect: raw.fAutoDetect.as_bool(), script: take(raw.lpszAutoConfigUrl), proxy: take(raw.lpszProxy), bypass: take(raw.lpszProxyBypass) }
}

fn by_address(config: &IeConfig) -> Option<Found> {
    Some(Found { server: https_server(config.proxy.as_deref()?)?, direct: no_proxy(config.bypass.as_deref().unwrap_or_default()) })
}

/// Asks the proxy script (or the network's, without an address) where an https address goes.
fn by_script(url: Option<&str>) -> Option<Found> {
    let script = url.map(HSTRING::from);
    // SAFETY: the session is closed before returning; all strings outlive the calls.
    let info = unsafe {
        let session = WinHttpOpen(w!("RID"), WINHTTP_ACCESS_TYPE_NO_PROXY, PCWSTR::null(), PCWSTR::null(), 0);
        if session.is_null() {
            return None;
        }
        let _ = WinHttpSetTimeouts(session, 3000, 3000, 3000, 3000);
        let mut options = WINHTTP_AUTOPROXY_OPTIONS { fAutoLogonIfChallenged: true.into(), ..Default::default() };
        match &script {
            Some(url) => (options.dwFlags, options.lpszAutoConfigUrl) = (WINHTTP_AUTOPROXY_CONFIG_URL, PCWSTR(url.as_ptr())),
            None => {
                options.dwFlags = WINHTTP_AUTOPROXY_AUTO_DETECT;
                options.dwAutoDetectFlags = WINHTTP_AUTO_DETECT_TYPE_DHCP | WINHTTP_AUTO_DETECT_TYPE_DNS_A;
            }
        }
        let mut info = WINHTTP_PROXY_INFO::default();
        let asked = WinHttpGetProxyForUrl(session, w!("https://cdn.winget.microsoft.com/"), &mut options, &mut info);
        let _ = WinHttpCloseHandle(session);
        asked.ok()?;
        info
    };
    let (proxy, bypass) = (take(info.lpszProxy), take(info.lpszProxyBypass));
    Some(Found { server: https_server(&proxy?)?, direct: no_proxy(&bypass.unwrap_or_default()) })
}

/// `127.0.0.1:7890`, several of them, or one per protocol: `http=…;https=…`. SOCKS is nothing the package
/// managers could use.
fn https_server(servers: &str) -> Option<Server> {
    let parts: Vec<&str> = servers.split([';', ' ']).map(str::trim).filter(|p| !p.is_empty()).collect();
    let of = |protocol: &str| parts.iter().find_map(|p| p.strip_prefix(protocol)?.strip_prefix('='));
    let one = of("https").or_else(|| parts.iter().copied().find(|p| !p.contains('='))).or_else(|| of("http"))?;
    Server::parse(one)
}

/// Windows' list of exceptions in the form the package managers know: `*.corp.example;<local>` → `.corp.example`.
fn no_proxy(bypass: &str) -> String {
    let names = bypass.split([';', ' ']).map(|p| p.trim().trim_start_matches('*'));
    names.filter(|p| !p.is_empty() && !p.contains(['*', '<', ',', '/'])).collect::<Vec<_>>().join(",")
}

// ---------------------------------------------------------------------------------------------------
// WinGet's permission to be told a proxy.

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WingetProxy {
    Allowed,
    /// An administrator has to allow it once.
    NotAllowed,
    /// A version without this option.
    TooOld,
    Missing,
}

pub fn winget_state() -> WingetProxy {
    let Some(exe) = updates::winget_exe() else { return WingetProxy::Missing };
    let said = updates::output_of(&exe, &["settings", "export"]).unwrap_or_default();
    match said.find('{').and_then(|at| serde_json::from_str::<Value>(said[at..].trim()).ok()).and_then(|v| v["adminSettings"]["ProxyCommandLineOptions"].as_bool()) {
        Some(true) => WingetProxy::Allowed,
        Some(false) => WingetProxy::NotAllowed,
        None => WingetProxy::TooOld,
    }
}

/// Needs administrator rights.
pub fn allow_winget(allowed: bool) -> Result<(), String> {
    let exe = updates::winget_exe().ok_or("WinGet is not available to the administrator account")?;
    updates::output_of(&exe, &["settings", if allowed { "--enable" } else { "--disable" }, "ProxyCommandLineOptions"]).map(drop)
}

// ---------------------------------------------------------------------------------------------------
// Trying it out.

#[derive(Serialize, Debug, Default)]
pub struct Trial {
    /// The proxy used; `None` when the way is direct.
    pub address: Option<String>,
    /// The address the internet sees.
    pub ip: String,
    /// Two letters, such as `HK`.
    pub country: String,
    pub city: String,
    pub provider: String,
    /// One question and its answer on an open connection.
    pub milliseconds: u64,
    pub sites: Vec<Site>,
}

#[derive(Serialize, Debug)]
pub struct Site {
    pub name: &'static str,
    /// `None` when it cannot be reached.
    pub milliseconds: Option<u64>,
}

const SITES: [(&str, &str); 4] =
    [("WinGet", "https://cdn.winget.microsoft.com/cache/source2.msix"), ("GitHub", "https://github.com/robots.txt"), ("PyPI", "https://pypi.org/simple/pip/"), ("npm", "https://registry.npmjs.org/npm/latest")];

/// Goes through the proxy the settings lead to and says where that comes out.
pub fn trial(settings: &Settings, password: &str) -> Result<Trial, String> {
    let server = match settings.mode {
        Mode::Off => None,
        Mode::Auto => system().map(|found| found.server),
        Mode::Manual => Some(Server::new(&settings.host, settings.port, &settings.username, password).ok_or(INCOMPLETE)?),
    };
    if let Some(server) = &server {
        reachable(server)?;
    }
    let route = Route { server: server.clone(), ..Route::default() };
    let agent = route.agent(Duration::from_secs(12));
    let mut out = std::thread::scope(|scope| {
        let sites: Vec<_> = SITES.iter().map(|&(name, url)| (name, scope.spawn({ let agent = &agent; move || time(agent, url) }))).collect();
        let whereabouts = whereabouts(&agent);
        let sites = sites.into_iter().map(|(name, t)| Site { name, milliseconds: t.join().ok().flatten() }).collect::<Vec<_>>();
        whereabouts.map(|found| Trial { sites, ..found })
    })?;
    out.address = server.as_ref().map(Server::address);
    Ok(out)
}

/// Whether something listens there, that speaks HTTP and accepts the sign-in.
fn reachable(server: &Server) -> Result<(), String> {
    let address = (server.host.as_str(), server.port).to_socket_addrs().ok().and_then(|mut a| a.next()).ok_or(UNREACHABLE)?;
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(5)).map_err(|_| UNREACHABLE)?;
    let mut ask = || -> io::Result<String> {
        stream.set_read_timeout(Some(Duration::from_secs(12)))?;
        stream.write_all(connect_head("www.cloudflare.com:443", server).as_bytes())?;
        let (head, _) = read_head(&mut stream)?;
        Ok(head)
    };
    match ask().ok().and_then(|head| head.split(' ').nth(1).and_then(|code| code.parse::<u16>().ok())) {
        Some(407) => Err(REFUSED.into()),
        Some(200..=299) => Ok(()),
        Some(code) => Err(format!("{NO_INTERNET}\nHTTP {code}")),
        None => Err(NO_INTERNET.into()),
    }
}

fn time(agent: &ureq::Agent, url: &str) -> Option<u64> {
    let started = Instant::now();
    let response = agent.head(url).call().ok()?;
    (response.status().as_u16() < 500).then(|| started.elapsed().as_millis() as u64)
}

fn whereabouts(agent: &ureq::Agent) -> Result<Trial, String> {
    let get = |url: &str| -> Result<String, String> {
        let mut response = agent.get(url).call().map_err(|e| format!("{NO_INTERNET}\n{e}"))?;
        let text = response.body_mut().with_config().limit(64 * 1024).read_to_string().map_err(|e| format!("{NO_INTERNET}\n{e}"))?;
        if response.status().as_u16() == 200 { Ok(text) } else { Err(format!("{NO_INTERNET}\nHTTP {}", response.status().as_u16())) }
    };
    const TRACE: &str = "https://www.cloudflare.com/cdn-cgi/trace";
    let mut out = Trial::default();
    let first = get(TRACE);
    if let Ok(text) = &first {
        let of = |name: &str| text.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix('=')).unwrap_or_default().to_string();
        (out.ip, out.country) = (of("ip"), of("loc"));
        // The connection is open now: these measure the way, not the greeting.
        let mut times: Vec<u64> = (0..3).filter_map(|_| { let at = Instant::now(); get(TRACE).ok().map(|_| at.elapsed().as_millis() as u64) }).collect();
        times.sort_unstable();
        out.milliseconds = times.get(times.len() / 2).copied().unwrap_or_default();
    }
    // Knows the city and the provider as well.
    let started = Instant::now();
    if let Some(v) = get("https://ipwho.is/").ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).filter(|v| v["success"] == true) {
        let of = |v: &Value| v.as_str().unwrap_or_default().to_string();
        if out.ip.is_empty() {
            (out.ip, out.milliseconds) = (of(&v["ip"]), started.elapsed().as_millis() as u64);
        }
        // Not when it saw another address, as with a proxy that changes its exit.
        if v["ip"] == out.ip.as_str() {
            (out.country, out.city, out.provider) = (of(&v["country_code"]), of(&v["city"]), of(&v["connection"]["isp"]));
        }
    }
    if out.ip.is_empty() { Err(first.err().unwrap_or(NO_INTERNET.into())) } else { Ok(out) }
}

// ---------------------------------------------------------------------------------------------------
// The relay.

struct Relay {
    port: u16,
    stop: Arc<AtomicBool>,
}

impl Relay {
    fn start(server: Server) -> io::Result<Relay> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let relay = Relay { port: listener.local_addr()?.port(), stop: Arc::default() };
        let stop = relay.stop.clone();
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let server = server.clone();
                std::thread::spawn(move || drop(pass_on(client, &server)));
            }
        });
        Ok(relay)
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Wakes the thread that waits for a connection.
        let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port));
    }
}

fn connect_head(target: &str, server: &Server) -> String {
    format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n{}\r\n", authorization(server))
}

fn authorization(server: &Server) -> String {
    if server.username.is_empty() {
        return String::new();
    }
    format!("Proxy-Authorization: Basic {}\r\n", base64(format!("{}:{}", server.username, server.password).as_bytes()))
}

/// Up to and including the empty line, and what came behind it.
fn read_head(stream: &mut TcpStream) -> io::Result<(String, Vec<u8>)> {
    let (mut bytes, mut buf) = (Vec::new(), [0u8; 4096]);
    loop {
        if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = bytes.split_off(end + 4);
            return Ok((String::from_utf8_lossy(&bytes).into_owned(), rest));
        }
        let n = stream.read(&mut buf)?;
        if n == 0 || bytes.len() > 64 * 1024 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        bytes.extend_from_slice(&buf[..n]);
    }
}

/// One connection: its first request gets the sign-in, then bytes go back and forth.
fn pass_on(mut client: TcpStream, server: &Server) -> io::Result<()> {
    client.set_read_timeout(Some(Duration::from_secs(30)))?;
    let (head, rest) = read_head(&mut client)?;
    client.set_read_timeout(None)?;
    let mut upstream = TcpStream::connect((server.host.as_str(), server.port))?;
    upstream.write_all(signed(&head, server).as_bytes())?;
    upstream.write_all(&rest)?;
    let (mut from_client, mut to_upstream) = (client.try_clone()?, upstream.try_clone()?);
    let up = std::thread::spawn(move || {
        let _ = io::copy(&mut from_client, &mut to_upstream);
        let _ = to_upstream.shutdown(Shutdown::Write);
    });
    let _ = io::copy(&mut upstream, &mut client);
    let _ = client.shutdown(Shutdown::Both);
    let _ = up.join();
    Ok(())
}

fn signed(head: &str, server: &Server) -> String {
    let mut lines = head.trim_end().split("\r\n");
    let request = lines.next().unwrap_or_default();
    let mut out = format!("{request}\r\n{}", authorization(server));
    let tunnel = request.starts_with("CONNECT ");
    for line in lines {
        let name = line.split(':').next().unwrap_or_default().to_ascii_lowercase();
        // A second request on the same connection would go without the sign-in, so there is none.
        if name == "proxy-authorization" || (!tunnel && matches!(name.as_str(), "connection" | "proxy-connection")) {
            continue;
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    if !tunnel {
        out.push_str("Connection: close\r\n");
    }
    out + "\r\n"
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - chunk.len()));
        for i in 0..4 {
            out.push(if i <= chunk.len() { DIGITS[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxies_of_windows_are_read_in_all_their_forms() {
        let at = |text| https_server(text).map(|s| s.address());
        assert_eq!(at("127.0.0.1:7890").as_deref(), Some("127.0.0.1:7890"));
        assert_eq!(at("http=a:1;https=b:2;socks=c:3").as_deref(), Some("b:2"));
        assert_eq!(at("http://proxy.corp.example:8080/").as_deref(), Some("proxy.corp.example:8080"));
        assert_eq!(at("one:80; two:81").as_deref(), Some("one:80"));
        assert_eq!(at("[::1]:3128").as_deref(), Some("[::1]:3128"));
        assert_eq!((at("socks=127.0.0.1:1080"), at("host"), at("h:0")), (None, None, None));
        assert_eq!(no_proxy("<local>;*.corp.example;10.*;intranet"), ".corp.example,intranet");
    }

    #[test]
    fn nothing_but_an_address_reaches_a_command_line() {
        for bad in ["", "a b", "a&calc", "a\"b", "-x", "a/b", "a%PATH%"] {
            assert!(Server::new(bad, 80, "", "").is_none(), "{bad}");
        }
        assert!(Route::through(Some(&Via { url: "http://a:1 & calc".into(), manual: true })).is_err());
        let incomplete = Settings { mode: Mode::Manual, host: "127.0.0.1".into(), ..Settings::default() };
        assert_eq!(Route::open(&incomplete, "").err().as_deref(), Some(INCOMPLETE));
    }

    #[test]
    fn a_route_by_hand_goes_before_the_tools_own_settings() {
        let names = |route: &Route| route.env().into_iter().map(|(name, _)| name).collect::<Vec<_>>();
        let found = Route::through(Some(&Via { url: "http://p:1".into(), manual: false })).unwrap();
        assert_eq!(names(&found), ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"]);
        assert!(found.winget_arguments().is_empty() && found.covers_winget());
        let mut manual = Route::through(Some(&Via { url: "http://p:1".into(), manual: true })).unwrap();
        assert!(names(&manual).contains(&"PIP_PROXY".to_string()));
        assert!(!manual.covers_winget() && manual.winget_arguments().is_empty());
        manual.winget = true;
        assert_eq!(manual.winget_arguments(), ["--proxy", "http://p:1"]);
        assert_eq!(manual.choco_arguments(), " --proxy=http://p:1");
        assert!(Route::default().env().is_empty() && Route::default().covers_winget());
    }

    #[test]
    fn base64_is_what_everybody_expects() {
        assert_eq!(["", "a", "ab", "abc", "me:p@ss"].map(|t| base64(t.as_bytes())), ["", "YQ==", "YWI=", "YWJj", "bWU6cEBzcw=="]);
    }

    /// A proxy that wants `me:p@ss`, lets a tunnel through to an echo and reports the heads it got.
    fn guarded() -> (u16, std::sync::mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (sender, heads) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let sender = sender.clone();
                std::thread::spawn(move || {
                    let Ok((head, _)) = read_head(&mut stream) else { return };
                    let ok = head.contains("Proxy-Authorization: Basic bWU6cEBzcw==\r\n");
                    let _ = sender.send(head);
                    let _ = stream.write_all(if ok { b"HTTP/1.1 200 OK\r\n\r\n" } else { b"HTTP/1.1 407 Who are you\r\n\r\n" });
                    if ok {
                        let mut buf = [0u8; 64];
                        while let Ok(n @ 1..) = stream.read(&mut buf) {
                            let _ = stream.write_all(&buf[..n]);
                        }
                    }
                });
            }
        });
        (port, heads)
    }

    #[test]
    fn the_relay_signs_in_and_passes_everything_on() {
        let (port, heads) = guarded();
        let relay = Relay::start(Server::new("127.0.0.1", port, "me", "p@ss").unwrap()).unwrap();
        let mut stream = TcpStream::connect(("127.0.0.1", relay.port)).unwrap();
        stream.write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n").unwrap();
        assert!(read_head(&mut stream).unwrap().0.starts_with("HTTP/1.1 200"));
        stream.write_all(b"ping").unwrap();
        let mut back = [0u8; 4];
        stream.read_exact(&mut back).unwrap();
        assert_eq!(&back, b"ping");
        assert!(heads.recv().unwrap().starts_with("CONNECT example.com:443 HTTP/1.1\r\n"));

        let plain = signed("GET http://a/ HTTP/1.1\r\nHost: a\r\nConnection: keep-alive\r\nProxy-Authorization: x\r\n\r\n", &Server::new("p", 1, "me", "p@ss").unwrap());
        assert_eq!(plain, "GET http://a/ HTTP/1.1\r\nProxy-Authorization: Basic bWU6cEBzcw==\r\nHost: a\r\nConnection: close\r\n\r\n");

        // Gone with the route.
        let port = relay.port;
        drop((relay, stream));
        std::thread::sleep(Duration::from_millis(100));
        assert!(TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(500)).is_err());
    }

    #[test]
    fn a_wrong_password_and_a_wrong_address_are_told_apart() {
        let (port, _heads) = guarded();
        let at = |port, password| reachable(&Server::new("127.0.0.1", port, "me", password).unwrap());
        assert_eq!(at(port, "p@ss"), Ok(()));
        assert_eq!(at(port, "wrong"), Err(REFUSED.into()));
        let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        assert_eq!(at(free, "p@ss"), Err(UNREACHABLE.into()));
    }
}
