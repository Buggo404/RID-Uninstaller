<a name="english"></a>

<div align="center">

<img src="client/crates/rid-app/app-icon.png" width="112" alt="RID" />

# RID Uninstaller

**English** · [简体中文](#简体中文)

**Uninstall apps, review what’s left, and restore items from quarantine.**

Free and open source for Windows 10 and 11 (x64). Built with Rust, Tauri 2 and Vue 3. No ads. No account required.

[![Release](https://img.shields.io/github/v/release/Buggo404/RID-Uninstaller?color=black&label=release)](https://github.com/Buggo404/RID-Uninstaller/releases/latest)
[![License](https://img.shields.io/badge/license-MIT-black)](LICENSE)
![Platform](https://img.shields.io/badge/Windows-10%20%2F%2011%20x64-black)
![Rust](https://img.shields.io/badge/Rust-2024-black)
![Tauri](https://img.shields.io/badge/Tauri-2-black)

[Download](https://github.com/Buggo404/RID-Uninstaller/releases/latest) · [Features](#features) · [Build from source](#build-from-source) · [Report a bug](https://github.com/Buggo404/RID-Uninstaller/issues) · [Contributors](#contributors)

<img src="docs/screenshot.png" width="880" alt="RID Uninstaller showing installed programs and details for the selected app" />

</div>

## How cleanup works

An uninstaller may leave settings, services or shortcuts behind. A folder named after the publisher might also hold data for another app. RID shows why it flagged each item so you can decide what to keep.

1. Select a program and run its own uninstaller.
2. Review the remaining items. Check the path, the evidence and any document warnings before you confirm.
3. If you need something back, open **Quarantine** and restore the cleanup batch.

<div align="center">
<img src="docs/demo.gif" width="800" alt="Uninstalling an app, reviewing leftover items and restoring a cleanup batch from Quarantine" />
</div>

## Download and install

Choose a file from the [latest release](https://github.com/Buggo404/RID-Uninstaller/releases/latest):

- **Installer** (`RID-Uninstaller-<version>-setup.exe`): installs RID for all users of the computer.
- **Portable** (`RID-Uninstaller-<version>-portable.zip`): extract the entire archive to a trusted, writable folder and run `Rid Uninstaller.exe`. Keep the `portable` marker beside it. Requires the WebView2 Runtime.

Both editions can update themselves. RID continues an interrupted download where it stopped and checks the file's signature before using it. The portable edition replaces only its own program files, keeps `data`, and goes back to the previous version if the new one does not start. You can enable automatic updates in Preferences.

Portable 0.2.1 and earlier cannot do this yet: exit RID and extract the new archive over the old one once.

In the portable edition, `data` holds your settings and the records of what you removed without administrator rights. Records of administrator work are kept in `ProgramData`, and quarantined files stay on their original drives, so copying `data` alone is not a backup.

**Windows code signing:** Neither edition is Authenticode-signed yet. SmartScreen may show “Unknown publisher”. Compare the SHA-256 hash of your download with `SHA256SUMS.txt` in the same release, or [build from source](#build-from-source). Signing through the SignPath Foundation is planned, see the [Code signing policy](#code-signing-policy).

[GitHub Actions](https://github.com/Buggo404/RID-Uninstaller/actions) builds both editions. Separately, RID's in-app updater verifies the signature of the installer or portable archive against a built-in public key.

## Features

| Feature | What you can do |
| --- | --- |
| Search | Press `Ctrl+K` to search programs, startup entries, updates and leftovers at once. Chinese names can be found by pinyin or initials. |
| Drag and drop | Drop shortcuts, programs or folders on the window, or on RID's desktop icon, to uninstall what they belong to. RID asks when the match is not clear. |
| Installed programs | Browse registry and MSI entries, Microsoft Store apps, and software installed through Steam, Scoop and Chocolatey in one list. |
| Post-uninstall scan | Review folders, registry entries, file associations, services and shortcuts tied to the program you just removed. Each finding shows its evidence. Usage records kept by Windows are listed separately and not preselected. Under **Preferences → Uninstall & quarantine** you can have everything selected, or removed to quarantine without showing the list. |
| Leftovers overview | Look for broken references and possible remnants of earlier uninstalls without selecting a program first. **Select all** checks everything the chosen category and the search show, and asks before it includes folders. |
| Unlisted programs | Search a folder or drive for programs that have an uninstaller but are not registered with Windows, which is common for games. RID opens the uninstaller of Inno Setup and NSIS programs, one at a time and always with its own window. It does not run one whose program was moved or copied, or that could empty a folder shared by several programs. |
| Force removal | Review and remove an app's remaining files and registry entries when its own uninstaller is missing or broken. |
| Batch and silent uninstall | Click a program's icon to pick several and uninstall them together. Ctrl and Shift work as well. Use silent mode when the original installer supports it. |
| Quarantine | Restore a cleanup batch, set a retention period or opt into permanent deletion. |
| Install and trace | Run a setup through RID to record file and registry changes for later cleanup. The setup's own wizard is shown unless you choose a silent installation. It uses Event Tracing for Windows (ETW), without a custom driver. |
| Startup | Inspect and manage Run keys, startup folders, scheduled tasks and Store startup entries. Available actions depend on the source. |
| File Explorer | Enable context menu actions to uninstall an app from its shortcut or install and trace a setup file. |
| Ask AI | Ask about a program, a startup entry or an item in the uninstall wizard. Use the project server or your own OpenAI-compatible provider. |
| Command line | List, scan, uninstall and restore from scripts with `rid.exe`. Use JSON output and exit codes to distinguish different outcomes. |
| Software updates | Check WinGet, Scoop, Chocolatey, npm, pip, Cargo, .NET tools and vcpkg. Update one package, a selection or all, with live output and without console windows. For WinGet and pip, you can also save the installer without running it. The page shows what each source answered and why one could not be read, and how far each download and installation is. Under **Preferences → Software updates** you can update several at once and set a proxy. |
| Installer detection | Recognize MSI, Inno Setup, NSIS, InstallShield, WiX Burn, Squirrel and other formats. RID suggests silent switches where known. |

The interface supports English, Simplified Chinese, Brazilian Portuguese, Spanish, Russian, French and Japanese. Choose a light, dark, or Catppuccin Frappé theme, or follow Windows. Font, text size and interface zoom can be changed under **Preferences**.

### Scanning for older leftovers

Open **Tools → Leftovers** to check common locations. Only broken references are preselected: shortcuts, startup entries, scheduled tasks, services and uninstall entries whose targets appear to be missing.

Review other findings individually: folders and `HKCU\Software` keys with no known owner, Store app data, Steam folders, empty installer-cache directories and developer caches such as npm, pnpm, Cargo, pip, Go and NuGet.

**The total is not a recommendation to delete everything.** A cache can belong to a tool you still use. Removing it may require another download or rebuild. See [scan rules and limits](docs/orphan-scan.md).

### Command line

From the directory containing `rid.exe`, list programs and preview a cleanup without changing anything:

```powershell
.\rid.exe list --json
.\rid.exe scan "7-Zip" --json > plan.json
.\rid.exe uninstall "7-Zip" --only plan.json --dry-run
```

Use a name from your own list. Before the third command, edit `plan.json` to remove entries for items you want to keep. **Every entry left in the file counts as approved**, even uncertain matches. Keep `--dry-run` until you have checked the result.

`--only` limits RID's cleanup to targets in both the reviewed file and a fresh scan. It does **not** control the program's own uninstaller. Run `rid.exe` without arguments for commands, output formats and exit codes.

## What RID protects

- **Protected locations:** RID rechecks paths before removing leftovers. It refuses the Windows directory, the roots of Program Files and Documents, and folders containing other installed programs.
- **Evidence:** A recorded installation path or a shortcut target is stronger evidence than a similar name. Name-only matches are not selected by default.
- **Documents:** RID flags recognized document types and leaves folders containing them unchecked. A zero count does not rule out personal files or game saves.
- **Recovery:** By default, RID moves files into quarantine and backs up registry entries before removing them. Restore a batch before it expires or is purged.

Quarantine can restore items RID saved. It cannot reinstall the app, undo changes made by its own uninstaller or recover permanently deleted items.

## Permissions and privacy

RID's window runs with your ordinary rights. Work that needs an administrator, such as cleaning protected locations, changing machine-wide registry entries or tracing an installation, goes to a helper that Windows asks you to approve. One approval covers a batch of work, and the helper closes when RID does or after ten idle minutes. If you decline, only that part is skipped. An installer or uninstaller may still ask for its own approval.

| When | What goes online |
| --- | --- |
| Looking up cleanup rules | RID sends a key derived from the selected program's name and the cached rule revision to the rules server. |
| Checking for RID updates | RID fetches release details and, when updating, downloads the new version. It does not send your installed-program list for this check. |
| Checking or installing package updates | Package managers contact their configured sources. RID also queries crates.io and NuGet by package name for Cargo and .NET tools. |
| Testing the proxy | RID asks Cloudflare and ipwho.is for your public address and its region, and tries to reach WinGet, GitHub, PyPI and npm. Only when you click **Test**. |
| Choosing **Ask AI** | Depending on the item, RID sends details such as its name, publisher, version, path, command line, scan evidence and up to 40 file or folder names. It replaces the current profile path with `%USERPROFILE%`. |

The project server forwards questions to its configured AI provider and caches answers. Set **Preferences → AI service** to send questions directly to your own provider instead: enter its address and key, fetch the list of models, pick one and test it. Context length, output limit, temperature, reasoning effort and other options are under **Advanced**. The API key is stored in Windows Credential Manager and only sent to the address it was saved for.

RID has no user analytics or telemetry. The server keeps access logs. You can [host it yourself](#server) and set `RID_SERVER` when building the client.

To keep RID from contacting its server at all, turn on **Preferences → Offline mode**. Cleanup rules, RID's update checks and the project's AI answers are then off; your own AI service and package managers are not affected.

## Code signing policy

Releases are not Authenticode-signed yet. RID intends to use the [SignPath Foundation](https://signpath.org/) for this; once the project is accepted: free code signing provided by [SignPath.io](https://signpath.io/), certificate by [SignPath Foundation](https://signpath.org/).

- **What gets signed:** only binaries built by [GitHub Actions](https://github.com/Buggo404/RID-Uninstaller/actions) from this repository.
- **Committers and reviewers:** [@Buggo404](https://github.com/Buggo404). Contributions from others are reviewed before they are merged.
- **Approvers:** [@Buggo404](https://github.com/Buggo404). Every release is approved by hand before it is signed.
- **Privacy policy:** what RID sends over the network, and when, is listed under [Permissions and privacy](#permissions-and-privacy).

## How RID compares

| | RID | Geek Uninstaller | Revo Uninstaller | Bulk Crap Uninstaller |
| --- | --- | --- | --- | --- |
| License | MIT | Proprietary | Proprietary | Apache-2.0 |
| Price | Free | Free for personal use | Free and paid Pro editions | Free |
| Recovery after cleanup | Restore files and registry entries by batch | No built-in undo | Restore points, registry backups, Recycle Bin | Registry backups, Recycle Bin |
| Install tracing | Yes | No | Pro only | No |

[Geek](https://geekuninstaller.com/) offers a single portable executable and ARM64 support. [BCUninstaller](https://www.bcuninstaller.com/) specializes in unattended bulk removal. [Revo](https://www.revouninstaller.com/) maintains a library of installation logs.

This comparison reflects the projects' websites and manuals as of November 2026. Please [report corrections](https://github.com/Buggo404/RID-Uninstaller/issues).

## Project status

RID is in the 0.3.x series. Uninstall, cleanup, quarantine, startup management, Explorer integration and the CLI are available in both editions.

- MSI install tracing needs more testing. If RID reports lost events, treat the trace as incomplete.
- WinGet detection parses console tables and works best with English or Chinese output. vcpkg support is limited to classic mode.
- The server supports OpenAI and Anthropic APIs with per-feature prompts. The optional client-side provider uses OpenAI-compatible Chat Completions.
- Windows code signing, native ARM64 builds and more translations are planned. The [WinGet package submission](https://github.com/microsoft/winget-pkgs/pull/487399) is separate from RID's ability to update WinGet packages.

## Build from source

On Windows 10/11 x64, install stable Rust with the MSVC toolchain (edition 2024), Visual Studio C++ Build Tools, the Windows SDK, WebView2, Node.js 24 and pnpm 10. Start each example at the repository root.

```powershell
cd client
.\scripts\build.ps1
```

The script runs the core tests, builds `rid.exe` and the desktop app, and creates `client\target\release\bundle\nsis\Rid Uninstaller_<version>_x64-setup.exe`.

To run the desktop app in development mode:

```powershell
cd client\crates\rid-app
pnpm install --frozen-lockfile
pnpm tauri dev
```

The default server is `https://rid.bitheart.top`. Set the `RID_SERVER` environment variable **before building** to use another server.

### Server

The optional server provides cleanup rules, RID updates, AI answers and an admin interface. It uses Node.js, Fastify, Vue 3 and PostgreSQL. To run it with Docker Compose:

```powershell
cd server
if (-not (Test-Path .env)) { Copy-Item .env.example .env }
# Edit .env before continuing.
docker compose up -d --build
```

Set `RID_DB_PASSWORD` to a random alphanumeric password and `RID_ADMIN_TOKEN` to a random token of at least 24 characters. For local use, set `RID_PORT=127.0.0.1:8080`. Keep `.env` private.

Open `/admin` on your server. The first API startup logs the initial `admin` password once. Change it on first sign-in.

To import [starter rules](server/seed/rules.txt), set `RID_SERVER` and `RID_ADMIN_TOKEN` in your shell and run `node scripts/seed.mjs` from `server/`. This replaces rules for the listed programs. Use `rid key "<program name>"` to find a program's key.

## Repository layout

- [`client/crates/rid-core`](client/crates/rid-core) — inventory, scanning, safety checks, cleanup and recovery.
- [`client/crates/rid-app`](client/crates/rid-app) — Tauri desktop app and Vue 3 interface.
- [`client/crates/rid-cli`](client/crates/rid-cli) — the `rid` command-line tool.
- [`server`](server) — rules, updates, AI and administration.

## Feedback

[Open an issue](https://github.com/Buggo404/RID-Uninstaller/issues) with your RID version, Windows version and steps to reproduce. For false positives or missed leftovers, include the program name and relevant paths with personal information removed.

## Contributors

Thank you to the people who contributed code and translations:

- [@stokeer](https://github.com/stokeer) — [Brazilian Portuguese interface](https://github.com/Buggo404/RID-Uninstaller/pull/2).
- [@Cayetano97](https://github.com/Cayetano97) — [Spanish interface](https://github.com/Buggo404/RID-Uninstaller/pull/3) and [global leftovers scan, including developer caches](https://github.com/Buggo404/RID-Uninstaller/pull/8).
- [@Yamenko](https://github.com/Yamenko) — [Russian interface](https://github.com/Buggo404/RID-Uninstaller/pull/5), [custom AI providers](https://github.com/Buggo404/RID-Uninstaller/pull/6) and [Russian wording for Leftovers](https://github.com/Buggo404/RID-Uninstaller/pull/9).
- [@vexeno](https://github.com/vexeno) — [interface font, text size and zoom, and Steam icons](https://github.com/Buggo404/RID-Uninstaller/pull/23).
- [@Lib-LOCALE](https://github.com/Lib-LOCALE) — [French interface](https://github.com/Buggo404/RID-Uninstaller/pull/27), [stricter checks of the rules server, helper channel and trace paths](https://github.com/Buggo404/RID-Uninstaller/pull/28) and [Catppuccin Frappé theme](https://github.com/Buggo404/RID-Uninstaller/pull/33).
- [@07egta](https://github.com/07egta) — [Japanese interface](https://github.com/Buggo404/RID-Uninstaller/pull/36).
- [@purusfons](https://github.com/purusfons) — [clearer separation of actions and details in Leftovers](https://github.com/Buggo404/RID-Uninstaller/pull/41).

Thanks also to the people whose reports and ideas shaped RID:

- [@daiwenzh5](https://github.com/Buggo404/RID-Uninstaller/issues/4) — duplicate entries in the update list.
- [@koshikai](https://github.com/Buggo404/RID-Uninstaller/issues/7) — CLI exit codes, JSON output and reviewed cleanup plans.
- [@wu8829](https://github.com/wu8829) — [drag and drop, global search and visible update progress](https://github.com/Buggo404/RID-Uninstaller/issues/10), and [wrong version numbers in updates](https://github.com/Buggo404/RID-Uninstaller/issues/13).
- [@cristianmora28](https://github.com/Buggo404/RID-Uninstaller/issues/31) — finding programs that are not registered with Windows.
- [@purusfons](https://github.com/purusfons) — [bulk selection in Leftovers](https://github.com/Buggo404/RID-Uninstaller/issues/39), and [reporting the false positive to Kaspersky](https://github.com/Buggo404/RID-Uninstaller/issues/35).
- [@tykx1373](https://github.com/Buggo404/RID-Uninstaller/issues/45) — tracing failed WinGet updates to missing administrator rights, and testing the fix.
- [@ariacosmos](https://github.com/Buggo404/RID-Uninstaller/issues/47) — tracking down a leftover scan that took data of a program in use.

And to everyone else who [opened an issue](https://github.com/Buggo404/RID-Uninstaller/issues?q=is%3Aissue).

[All contributors](https://github.com/Buggo404/RID-Uninstaller/graphs/contributors) · [Translation strings](client/crates/rid-app/ui/src/i18n.ts) — new translations and corrections are welcome.

## Acknowledgments

[UniGetUI](https://github.com/Devolutions/UniGetUI) (MIT, C#) inspired the unified updates view. RID does not use its code. Package parsing and commands are implemented in Rust in [updates.rs](client/crates/rid-core/src/updates.rs), and installer detection in [installer.rs](client/crates/rid-core/src/installer.rs).

## License

[MIT](LICENSE)

---

## 简体中文

<div align="center">

[English](#english) · **简体中文**

**卸载程序，逐项核对残留，误清理的项目可从隔离区还原。**

RID 是一款适用于 Windows 10 / 11（x64）的免费开源卸载工具。使用 Rust、Tauri 2 和 Vue 3 开发，无广告，无需注册。

[下载](https://github.com/Buggo404/RID-Uninstaller/releases/latest) · [功能](#功能) · [自己构建](#构建) · [问题反馈](https://github.com/Buggo404/RID-Uninstaller/issues) · [贡献者](#贡献者)

<img src="docs/screenshot.png" width="880" alt="RID Uninstaller 的已安装程序列表与软件详情" />

</div>

### 它解决什么问题

程序自带的卸载器可能留下配置、服务和快捷方式。一个以厂商命名的文件夹，也可能存着同一厂商其他软件的数据。RID 会说明每项残留是怎么找到的，由你决定哪些该保留。

1. 选中程序，先运行它自己的卸载器。
2. 核对剩余项目的路径、判断依据和文档提示，确认后再清理。
3. 如果发现删错了，打开**隔离区**，按批次还原清理过的项目。

<div align="center">
<img src="docs/demo.gif" width="800" alt="卸载程序、检查残留并从隔离区还原一次清理" />
</div>

### 下载与安装

到[最新发布页](https://github.com/Buggo404/RID-Uninstaller/releases/latest)选择适合你的版本：

- **安装版**（`RID-Uninstaller-<版本>-setup.exe`）：为这台电脑的所有用户安装 RID。
- **便携版**（`RID-Uninstaller-<版本>-portable.zip`）：将整个压缩包解压到可信、可写的目录，运行 `Rid Uninstaller.exe`。请保留同目录的 `portable` 标记文件。需要 WebView2 运行时。

两个版本都能在应用内更新。下载中断后可以从断点继续，使用前会验证文件签名。便携版只替换自己的程序文件，保留 `data` 目录；如果新版本无法启动，会恢复到原来的版本。可在首选项中启用自动更新。

0.2.1 及更早的便携版还没有这项功能，首次升级请先退出 RID，再将新压缩包解压覆盖。

便携版的 `data` 目录保存设置，以及无需管理员权限的删除记录。管理员操作的记录保存在 `ProgramData`，被隔离的文件仍在原来的磁盘上，单独复制 `data` 不能备份这些内容。

**Windows 代码签名：** 两个版本都还没有 Authenticode 签名，SmartScreen 可能提示“未知发布者”。请将下载文件的 SHA-256 与同一发布页的 `SHA256SUMS.txt` 对照，或[自己构建](#构建)。

两种版本都由 [GitHub Actions](https://github.com/Buggo404/RID-Uninstaller/actions) 构建。应用内更新使用独立的签名验证机制：RID 会使用内置公钥验证安装包或便携版压缩包的签名。

### 功能

| 功能 | 用途 |
| --- | --- |
| 全局搜索 | 按 `Ctrl+K` 同时搜索程序、启动项、更新和残留，中文名称支持拼音和首字母。 |
| 拖放卸载 | 把快捷方式、程序或文件夹拖进窗口，或拖到 RID 的桌面图标上，即可卸载对应的软件。无法确定归属时由你选择。 |
| 已安装程序 | 在同一列表查看注册表登记的程序、MSI、Microsoft Store 应用，以及 Steam、Scoop 和 Chocolatey 安装的软件。 |
| 卸载后扫描 | 查找与刚卸载的程序有关的文件夹、注册表项、文件关联、服务和快捷方式，逐项显示依据。Windows 自己留下的使用记录单独列出，默认不勾选。 |
| 残留总览 | 不必先选中程序，也能查找失效引用和以前卸载软件时可能留下的内容。“全选”会勾选当前类别和搜索条件下的所有结果，包含文件夹时会先询问。 |
| 查找未登记程序 | 在指定文件夹或磁盘里查找带有卸载程序、但没有在 Windows 中登记的程序（常见于游戏）。对 Inno Setup 和 NSIS 程序，RID 每次打开一个卸载程序，并始终显示它自己的窗口。程序被移动或复制过，或卸载程序可能清空多个程序共用的文件夹时，RID 不会运行它。 |
| 强制删除 | 卸载器损坏或丢失时，检查并清理程序留下的文件和注册表项。 |
| 批量与静默卸载 | 点击程序图标即可多选并一起卸载，也可使用 Ctrl 和 Shift 选择。原安装程序支持时，可以使用静默模式。 |
| 隔离区 | 按批次还原、设置保留时长，也可以选择永久删除。 |
| 安装并追踪 | 通过 RID 运行安装包，记录文件和注册表变化，供日后清理。默认显示安装向导，也可以选择静默安装。使用 Windows 自带的事件追踪（ETW），无需另装驱动。 |
| 启动项 | 查看和管理注册表 Run 项、启动文件夹、计划任务和商店应用的启动项。可用操作取决于来源。 |
| 资源管理器右键菜单 | 启用后，可右键快捷方式卸载对应程序，或右键安装包选择“安装并追踪”。 |
| 询问 AI | 分析程序、启动项或卸载向导中的残留项。可使用项目服务，也可配置自己的 OpenAI 兼容接口。 |
| 命令行 | 使用 `rid.exe` 枚举、扫描、卸载和还原。脚本可通过 JSON 输出和退出码区分执行结果。 |
| 软件更新 | 统一检查 WinGet、Scoop、Chocolatey、npm、pip、Cargo、.NET 工具和 vcpkg 的更新，可更新单项、所选项目或全部，不弹出命令行窗口，实时显示输出。WinGet 和 pip 的安装包还可以只下载、不安装。页面会列出每个来源的检查结果，来源无法读取时会说明原因，并分别显示下载和安装进度。在**首选项 → 软件更新**中可以开启并行更新和设置代理。 |
| 安装方式识别 | 识别 MSI、Inno Setup、NSIS、InstallShield、WiX Burn、Squirrel 等格式，在已知时提供静默参数。 |

界面支持英文、简体中文、巴西葡萄牙语、西班牙语、俄语、法语和日语。可选择浅色、深色、Catppuccin Frappé 或跟随 Windows，也可在**首选项**中更换字体、调整字号和界面缩放。

#### 查找以前的卸载残留

打开**工具 → 残留**，扫描常见位置。默认只勾选疑似失效的引用，包括目标文件找不到的快捷方式、启动项、计划任务、服务和卸载项。

其他候选项需要逐个核对，包括未找到归属的文件夹和 `HKCU\Software` 注册表项、商店应用数据、Steam 库文件夹、空的安装程序缓存目录，以及 npm、pnpm、Cargo、pip、Go、NuGet 等开发工具缓存。

**扫描结果的总大小不代表建议清理的空间。** 缓存可能属于仍在使用的工具，删除后可能需要重新下载或构建。详见[扫描规则和限制](docs/orphan-scan.md)。

#### 命令行

在 `rid.exe` 所在目录打开 PowerShell。以下示例列出程序并预演清理，不会执行卸载或删除：

```powershell
.\rid.exe list --json
.\rid.exe scan "7-Zip" --json > plan.json
.\rid.exe uninstall "7-Zip" --only plan.json --dry-run
```

请将示例名称换成你列表里的程序名。预演前，从 JSON 数组里删掉不想清理的条目。**留在文件里的每一项都视为已批准**，包括原本不确定的匹配项。核对结果前请保留 `--dry-run`。

`--only` 只限制 RID 的残留清理范围：项目必须同时出现在审核清单和重新扫描的结果中。它**不能限制程序自身卸载器的操作**。直接运行 `rid.exe` 可查看命令、输出格式和退出码。

### 如何降低误删风险

- **保护重要位置**：清理前重新检查路径，拒绝删除 Windows 目录、Program Files 和文档目录的根目录，以及包含其他已安装程序的文件夹。
- **显示判断依据**：安装路径、快捷方式的指向等比名称相似更可靠。只靠名称匹配的项目默认不勾选。
- **提示文档**：发现可识别的文档类型时，RID 会提示数量，相关文件夹默认不勾选。数量为零也不代表里面没有个人文件或游戏存档。
- **保留还原机会**：默认先把文件移入隔离区，备份注册表项后再删除。请在保留期结束或清空隔离区之前还原。

隔离区只能还原 RID 实际备份的项目，不能重装应用、撤销程序自身卸载器的操作，也不能恢复永久删除的内容。

### 权限与隐私

RID 的窗口以普通权限运行。清理受保护的位置、修改计算机级注册表项、追踪安装过程等操作需要管理员权限，由一个辅助进程完成，启动前 Windows 会请你确认。同一批操作只需确认一次，关闭 RID 或闲置十分钟后辅助进程自动退出。如果拒绝，只会跳过需要权限的部分。安装或卸载程序仍可能单独请求授权。

| 联网时机 | 发送的内容 |
| --- | --- |
| 查询残留规则 | 向规则服务器发送由所选程序名称生成的键和本地缓存的规则修订号。 |
| 检查 RID 自身更新 | 获取版本信息，更新时下载新版本。此检查不会上传已安装程序列表。 |
| 检查或安装软件包更新 | 包管理器会访问各自配置的软件源。RID 还会按包名向 crates.io 和 NuGet 查询 Cargo 和 .NET 工具的版本。 |
| 测试代理 | 通过 Cloudflare 和 ipwho.is 查询出口 IP 和地区，并尝试访问 WinGet、GitHub、PyPI 和 npm。只在点击“测试”时进行。 |
| 主动选择“询问 AI” | 根据询问对象，可能发送名称、发布者、版本、路径、命令行、扫描依据，以及最多 40 个文件或文件夹名称。当前用户的个人目录路径会替换为 `%USERPROFILE%`。 |

项目服务器会将问题转发给配置的 AI 服务商，并缓存回答。在**首选项 → AI 服务**中配置自己的服务后，问题改为直接发给该服务：填写接口地址和密钥，获取模型列表，选择模型并测试即可。上下文长度、最大输出、温度、推理强度等选项在**高级设置**中。API 密钥保存在 Windows 凭据管理器中，只会发给保存时对应的地址。

RID 不做用户行为统计，不收集遥测数据。服务器保留访问日志。你也可以[自行部署服务端](#服务端)，在构建客户端时指定 `RID_SERVER`。

如果不希望 RID 联系其服务器，可以开启**首选项 → 离线模式**。开启后不再查询清理规则、不检查 RID 更新、不使用项目的 AI；自定义 AI 服务和各包管理器不受影响。

### 和同类工具的区别

| | RID | Geek Uninstaller | Revo Uninstaller | Bulk Crap Uninstaller |
| --- | --- | --- | --- | --- |
| 许可证 | MIT | 闭源 | 闭源 | Apache-2.0 |
| 价格 | 免费 | 个人免费 | 免费版及付费 Pro 版 | 免费 |
| 清理后还原 | 文件和注册表项按批次还原 | 无内置撤销功能 | 还原点、注册表备份、回收站 | 注册表备份、回收站 |
| 安装追踪 | 有 | 无 | 仅 Pro 版 | 无 |

[Geek](https://geekuninstaller.com/) 提供单文件便携版和 ARM64 支持。[BCUninstaller](https://www.bcuninstaller.com/) 擅长无人值守的批量卸载。[Revo](https://www.revouninstaller.com/) 维护了自己的安装日志库。

对比依据各项目截至 2026 年 11 月的官网和手册。如有出入，欢迎[反馈更正](https://github.com/Buggo404/RID-Uninstaller/issues)。

### 当前状态

RID 目前处于 0.3.x 阶段。安装版和便携版均支持卸载、残留清理、隔离区、启动项管理、资源管理器集成和命令行。

- MSI 安装追踪仍需更多测试。如果 RID 提示丢失事件，请勿将这份记录视为完整清单。
- WinGet 检测依赖命令行表格解析，英文和中文输出下最稳。vcpkg 仅支持经典模式。
- 服务端支持 OpenAI 和 Anthropic 接口，可按功能调整提示词。客户端自定义服务使用 OpenAI 兼容的 Chat Completions 接口。
- Windows 代码签名、原生 ARM64 版本和更多翻译仍在计划中。[将 RID 收录到 WinGet 的申请](https://github.com/microsoft/winget-pkgs/pull/487399)与 RID 使用 WinGet 更新其他软件是两件事。

### 构建

需要 Windows 10 / 11 x64、稳定版 Rust（MSVC 工具链，支持 2024 edition）、Visual Studio C++ 生成工具、Windows SDK、WebView2、Node.js 24 和 pnpm 10。以下各段命令均从仓库根目录开始执行。

```powershell
cd client
.\scripts\build.ps1
```

脚本依次运行核心测试、构建 `rid.exe` 和桌面程序，生成安装包 `client\target\release\bundle\nsis\Rid Uninstaller_<版本>_x64-setup.exe`。

以开发模式运行桌面程序：

```powershell
cd client\crates\rid-app
pnpm install --frozen-lockfile
pnpm tauri dev
```

默认服务端为 `https://rid.bitheart.top`。如需使用其他服务器，请在**构建前**设置环境变量 `RID_SERVER`。

#### 服务端

可选的服务端提供残留规则、RID 更新、AI 回答和管理后台，基于 Node.js、Fastify、Vue 3 和 PostgreSQL。使用 Docker Compose 启动：

```powershell
cd server
if (-not (Test-Path .env)) { Copy-Item .env.example .env }
# 先编辑 .env，再执行下一行。
docker compose up -d --build
```

将 `RID_DB_PASSWORD` 设为只含字母和数字的随机密码，`RID_ADMIN_TOKEN` 设为至少 24 个字符的随机令牌。仅在本机使用时，设置 `RID_PORT=127.0.0.1:8080`。请勿公开 `.env`。

访问服务器的 `/admin`。初始 `admin` 密码只在 API 首次启动时输出到日志一次，首次登录后请立即修改。

导入[初始规则](server/seed/rules.txt)前，在终端设置 `RID_SERVER` 和 `RID_ADMIN_TOKEN`，然后在 `server/` 下运行 `node scripts/seed.mjs`。这会替换清单所列程序的现有规则。用 `rid key "<程序名称>"` 可查询对应的键。

### 目录

- [`client/crates/rid-core`](client/crates/rid-core)：程序枚举、扫描、安全检查、清理与还原。
- [`client/crates/rid-app`](client/crates/rid-app)：Tauri 桌面程序及 Vue 3 界面。
- [`client/crates/rid-cli`](client/crates/rid-cli)：`rid` 命令行工具。
- [`server`](server)：规则库、更新、AI 和管理后台。

### 反馈

请在 [Issues](https://github.com/Buggo404/RID-Uninstaller/issues) 中提供 RID 版本、Windows 版本和复现步骤。如果遇到误报或漏扫，请附上程序名称及相关路径，并先隐去个人信息。

### 贡献者

感谢为 RID 提交代码和翻译的贡献者：

- [@stokeer](https://github.com/stokeer)：[巴西葡萄牙语界面](https://github.com/Buggo404/RID-Uninstaller/pull/2)。
- [@Cayetano97](https://github.com/Cayetano97)：[西班牙语界面](https://github.com/Buggo404/RID-Uninstaller/pull/3)和[全局残留扫描及开发工具缓存](https://github.com/Buggo404/RID-Uninstaller/pull/8)。
- [@Yamenko](https://github.com/Yamenko)：[俄语界面](https://github.com/Buggo404/RID-Uninstaller/pull/5)、[自定义 AI 服务](https://github.com/Buggo404/RID-Uninstaller/pull/6)和[残留页俄语翻译优化](https://github.com/Buggo404/RID-Uninstaller/pull/9)。
- [@vexeno](https://github.com/vexeno)：[界面字体、字号、缩放和 Steam 图标](https://github.com/Buggo404/RID-Uninstaller/pull/23)。
- [@Lib-LOCALE](https://github.com/Lib-LOCALE)：[法语界面](https://github.com/Buggo404/RID-Uninstaller/pull/27)、[加强对规则服务器地址、提权通信和追踪文件路径的检查](https://github.com/Buggo404/RID-Uninstaller/pull/28)和 [Catppuccin Frappé 主题](https://github.com/Buggo404/RID-Uninstaller/pull/33)。
- [@07egta](https://github.com/07egta)：[日语界面](https://github.com/Buggo404/RID-Uninstaller/pull/36)。
- [@purusfons](https://github.com/purusfons)：[残留页操作区与详情的分隔](https://github.com/Buggo404/RID-Uninstaller/pull/41)。

也感谢这些朋友的反馈和建议，它们直接影响了 RID 的改进：

- [@daiwenzh5](https://github.com/Buggo404/RID-Uninstaller/issues/4)：反馈更新列表重复的问题。
- [@koshikai](https://github.com/Buggo404/RID-Uninstaller/issues/7)：提出命令行退出码、JSON 输出和按审核清单清理。
- [@wu8829](https://github.com/wu8829)：提出[拖放卸载、全局搜索和更新过程可视化](https://github.com/Buggo404/RID-Uninstaller/issues/10)，并反馈[更新页版本号错误](https://github.com/Buggo404/RID-Uninstaller/issues/13)。
- [@cristianmora28](https://github.com/Buggo404/RID-Uninstaller/issues/31)：提出查找未在 Windows 登记的程序。
- [@purusfons](https://github.com/purusfons)：提出[残留页批量勾选](https://github.com/Buggo404/RID-Uninstaller/issues/39)，并[向卡巴斯基提交误报](https://github.com/Buggo404/RID-Uninstaller/issues/35)。
- [@tykx1373](https://github.com/Buggo404/RID-Uninstaller/issues/45)：定位 WinGet 更新因缺少管理员权限而失败的原因，并实测修复。
- [@ariacosmos](https://github.com/Buggo404/RID-Uninstaller/issues/47)：查明残留扫描误列正在使用的程序数据。

也感谢每一位[提交过 issue](https://github.com/Buggo404/RID-Uninstaller/issues?q=is%3Aissue) 的朋友。

[查看全部贡献者](https://github.com/Buggo404/RID-Uninstaller/graphs/contributors) · [界面翻译文件](client/crates/rid-app/ui/src/i18n.ts) · 欢迎提交新语言或修正现有译文。

### 致谢

统一检查软件更新的思路参考了 [UniGetUI](https://github.com/Devolutions/UniGetUI)（MIT，C#）。RID 没有使用其代码。包管理器输出解析和命令拼装在 [updates.rs](client/crates/rid-core/src/updates.rs) 中用 Rust 实现，安装包类型识别见 [installer.rs](client/crates/rid-core/src/installer.rs)。

### 许可证

[MIT](LICENSE)

[Back to English](#english) · [返回简体中文](#简体中文)

<a href="https://star-history.com/#Buggo404/RID-Uninstaller&Date"><img src="https://api.star-history.com/svg?repos=buggo404%2Frid-uninstaller&type=Date" alt="Star history" width="600" /></a>
