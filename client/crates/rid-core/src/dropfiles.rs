//! Files dropped on the window while Rid runs as administrator.
//!
//! Windows keeps programs with ordinary rights, Explorer among them, from talking to an elevated window,
//! and the usual drag and drop is cut off with that. The older way, a message naming the files, may be let
//! through for a single window. The page cannot be that window: it belongs to the browser's process. So a
//! window of Rid's own, too faint to be seen, lies over it for as long as something is dragged in from
//! outside. What arrives is only looked up, never run, and nothing is removed without a confirmation.

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::RevokeDragDrop;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, FindWindowW, GA_ROOT, GWLP_USERDATA, GetAncestor, GetCursorPos,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, HWND_TOP, LWA_ALPHA, MSGFLT_ALLOW, RegisterClassW, SW_HIDE,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_COPYDATA,
    WM_DROPFILES, WM_NCDESTROY, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WindowFromPoint,
};
use windows::core::{HSTRING, w};

/// Undocumented, but what carries the list of files from the other process.
const WM_COPYGLOBALDATA: u32 = 0x0049;
const TICK_MS: u32 = 50;
/// How many ticks the cover stays once the button is up: the files come a moment later.
const LINGER: u32 = 10;

struct Cover {
    window: HWND,
    handler: Box<dyn Fn(Vec<String>)>,
    drag: Drag,
}

/// Follows the mouse button: only a drag that began outside the window can bring files.
#[derive(Default)]
struct Drag {
    down: bool,
    from_outside: bool,
    /// Ticks the cover still has to stay; 0 while it is hidden.
    left: u32,
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Show,
    Hide,
    Stay,
}

impl Drag {
    fn tick(&mut self, down: bool, over: bool) -> Step {
        if down && !self.down {
            self.from_outside = !over;
        }
        self.down = down;
        if down {
            if self.left == 0 && self.from_outside && over {
                self.left = LINGER;
                return Step::Show;
            }
            return Step::Stay;
        }
        match self.left {
            0 => Step::Stay,
            1 => {
                self.left = 0;
                Step::Hide
            }
            _ => {
                self.left -= 1;
                Step::Stay
            }
        }
    }
}

/// Lets files be dropped on `window`. To be called on the thread the window belongs to.
pub fn accept(window: isize, handler: impl Fn(Vec<String>) + 'static) {
    let window = HWND(window as *mut _);
    let class = w!("RidDropCover");
    // SAFETY: the class and its procedure live as long as the program. The state is given to the window
    // before any message that reads it can arrive, and is freed with the window (WM_NCDESTROY).
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else { return };
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(procedure), hInstance: module.into(), lpszClassName: class, ..Default::default() });
        // Owned by the window: always in front of it, and gone when it goes.
        let style = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let Ok(cover) = CreateWindowExW(style, class, None, WS_POPUP, 0, 0, 0, 0, Some(window), None, Some(module.into()), None) else {
            return;
        };
        let state = Box::new(Cover { window, handler: Box::new(handler), drag: Drag::default() });
        SetWindowLongPtrW(cover, GWLP_USERDATA, Box::into_raw(state) as isize);
        // Entirely transparent windows are not hit by the mouse; the faintest shade is.
        let _ = SetLayeredWindowAttributes(cover, COLORREF(0), 1, LWA_ALPHA);
        for message in [WM_DROPFILES, WM_COPYDATA, WM_COPYGLOBALDATA] {
            let _ = ChangeWindowMessageFilterEx(cover, message, MSGFLT_ALLOW, None);
        }
        // The usual drag and drop is looked for on the owner as well, and preferred. It cannot work here.
        let _ = RevokeDragDrop(window);
        DragAcceptFiles(cover, true);
        SetTimer(Some(cover), 1, TICK_MS, None);
    }
}

/// Starting Rid again hands its command line to the window already open. An elevated window has to let that
/// through too, or what was dropped on Rid's icon would get lost. `class` and `name` are of the window that
/// listens for it; one of another process is left alone.
pub fn accept_hand_over(class: &str, name: &str) {
    let mut pid = 0;
    // SAFETY: the strings outlive the calls; `pid` receives the owner.
    unsafe {
        if let Ok(window) = FindWindowW(&HSTRING::from(class), &HSTRING::from(name)) {
            GetWindowThreadProcessId(window, Some(&mut pid));
            if pid == GetCurrentProcessId() {
                let _ = ChangeWindowMessageFilterEx(window, WM_COPYDATA, MSGFLT_ALLOW, None);
            }
        }
    }
}

/// Is a mouse button held, and is the pointer over `window` with nothing in between?
fn mouse(window: HWND) -> (bool, bool) {
    let mut at = POINT::default();
    // SAFETY: plain queries; `at` receives the position.
    unsafe {
        let down = [VK_LBUTTON, VK_RBUTTON].iter().any(|key| GetAsyncKeyState(key.0.into()) < 0);
        let over = down && GetCursorPos(&mut at).is_ok() && GetAncestor(WindowFromPoint(at), GA_ROOT) == window;
        (down, over)
    }
}

unsafe extern "system" fn procedure(cover: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: null until `accept` stored the state, and again after WM_NCDESTROY freed it. Messages of one
    // window come one at a time, and nothing below leads to another of them while `drag` is borrowed.
    unsafe {
        let state = GetWindowLongPtrW(cover, GWLP_USERDATA) as *mut Cover;
        if state.is_null() {
            return DefWindowProcW(cover, message, w, l);
        }
        match message {
            WM_TIMER => {
                let window = (*state).window;
                let (down, over) = mouse(window);
                let step = (*state).drag.tick(down, over);
                let mut r = RECT::default();
                if step == Step::Show && GetWindowRect(window, &mut r).is_ok() {
                    let _ = SetWindowPos(cover, Some(HWND_TOP), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                } else if step == Step::Hide {
                    let _ = ShowWindow(cover, SW_HIDE);
                }
                LRESULT(0)
            }
            WM_DROPFILES => {
                let drop = HDROP(w.0 as *mut _);
                let files = (0..DragQueryFileW(drop, u32::MAX, None))
                    .map(|i| {
                        let mut name = vec![0u16; DragQueryFileW(drop, i, None) as usize + 1];
                        let len = DragQueryFileW(drop, i, Some(&mut name)) as usize;
                        String::from_utf16_lossy(&name[..len])
                    })
                    .collect();
                DragFinish(drop);
                ((*state).handler)(files);
                LRESULT(0)
            }
            WM_NCDESTROY => {
                SetWindowLongPtrW(cover, GWLP_USERDATA, 0);
                drop(Box::from_raw(state));
                DefWindowProcW(cover, message, w, l)
            }
            _ => DefWindowProcW(cover, message, w, l),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_drag_from_outside_is_covered() {
        let mut d = Drag::default();
        // Pressed outside, moved in, let go: shown at once, gone a little after.
        assert_eq!(d.tick(true, false), Step::Stay);
        assert_eq!(d.tick(true, true), Step::Show);
        assert_eq!(d.tick(true, false), Step::Stay);
        let steps: Vec<Step> = (0..LINGER + 2).map(|_| d.tick(false, false)).collect();
        assert_eq!(steps.iter().position(|s| *s == Step::Hide), Some(LINGER as usize - 1));
        assert_eq!(steps.iter().filter(|s| **s != Step::Stay).count(), 1);
        // Pressed inside: a click, or dragging the window itself.
        assert!([(true, true), (true, false), (true, true), (false, false)].map(|(down, over)| d.tick(down, over)).iter().all(|s| *s == Step::Stay));
    }
}
