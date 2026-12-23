//! The Explorer context menu of a file or folder.
//!
//! Menus live on a thread of their own that stays around, because windows
//! opened from a menu (such as Properties) need its message loop.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::thread;

use eframe::egui::Context;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, IContextMenu, IContextMenu2, IContextMenu3,
    IShellFolder, SHBindToParent, SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW,
    GetCursorPos, GetForegroundWindow, GetMessageW, MF_SEPARATOR, MF_STRING, MSG, PostMessageW,
    RegisterClassW, SW_SHOWNORMAL, SetForegroundWindow, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenuEx, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_DRAWITEM, WM_INITMENUPOPUP,
    WM_MEASUREITEM, WM_MENUCHAR, WM_NULL, WNDCLASSW, WS_POPUP,
};
use windows::core::{Interface, PCSTR, PCWSTR, Result, w};

use super::Choice;
use crate::task::{Task, poll};

const WM_REQUEST: u32 = WM_APP + 1;
const ZOOM: u32 = 1;
const COPY_PATH: u32 = 2;
const FIRST_SHELL: u32 = 100;
const LAST_SHELL: u32 = 0x7fff;

/// A menu that is open.
pub struct Menu(Option<Task<Choice>>);

impl Menu {
    /// Opens the menu at the mouse. `is_live` adds the commands of Explorer.
    pub fn open(ctx: &Context, path: String, is_live: bool, _is_root: bool) -> Self {
        let ctx = ctx.clone();
        let choice = show_menu(path, is_live, move || ctx.request_repaint());
        Self(Some(Task::from_receiver(choice)))
    }

    /// Returns the choice once the menu closes.
    pub fn poll(&mut self, _: &Context) -> Option<Choice> {
        let choice = poll(&mut self.0);
        // The menu thread can end without an answer.
        choice.or_else(|| self.0.is_none().then_some(Choice::Nothing))
    }
}

struct Request {
    path: String,
    /// Offer the commands of Explorer, which act on the real file.
    is_live: bool,
    reply: Sender<Choice>,
    wake: Box<dyn Fn() + Send>,
}

/// Shows the menu at the mouse. The choice arrives once the menu closes.
fn show_menu(path: String, is_live: bool, wake: impl Fn() + Send + 'static) -> Receiver<Choice> {
    static MENU_THREAD: OnceLock<Mutex<(Sender<Request>, isize)>> = OnceLock::new();
    let (reply, choice) = mpsc::channel();
    let thread = MENU_THREAD.get_or_init(|| {
        let (requests, receiver) = mpsc::channel();
        let (ready, window) = mpsc::channel();
        thread::spawn(move || {
            if let Err(error) = run(receiver, &ready) {
                eprintln!("context menus are not available: {error}");
            }
        });
        Mutex::new((requests, window.recv().unwrap_or(0)))
    });
    let (requests, window) = &*thread.lock().unwrap();
    // If the thread is gone, the caller sees a closed channel.
    let _ = requests.send(Request { path, is_live, reply, wake: Box::new(wake) });
    // SAFETY: posting to a window that no longer exists only fails.
    unsafe {
        let window = HWND(*window as *mut c_void);
        let _ = PostMessageW(Some(window), WM_REQUEST, WPARAM(0), LPARAM(0));
    }
    choice
}

thread_local! {
    /// Menu being shown, which draws some of its own items.
    static OPEN_MENU: RefCell<Option<IContextMenu>> = const { RefCell::new(None) };
}

fn run(requests: Receiver<Request>, ready: &Sender<isize>) -> Result<()> {
    // SAFETY: standard window setup. All COM objects and windows stay on this
    // thread, which keeps running its message loop.
    unsafe {
        OleInitialize(None)?;
        let instance = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: w!("RustSnifferMenu"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class.lpszClassName,
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )?;
        let _ = ready.send(window.0 as isize);

        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            if message.message == WM_REQUEST {
                for request in requests.try_iter() {
                    let choice = open(window, &request)
                        .unwrap_or_else(|e| Choice::Failed(e.message().to_string()));
                    let _ = request.reply.send(choice);
                    (request.wake)();
                }
                continue;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    Ok(())
}

/// # Safety
/// Must run on the menu thread, with a window that belongs to it.
unsafe fn open(window: HWND, request: &Request) -> Result<Choice> {
    unsafe {
        let shell = if request.is_live { Some(context_menu(window, &request.path)?) } else { None };
        let menu = CreatePopupMenu()?;
        AppendMenuW(menu, MF_STRING, ZOOM as usize, w!("&Zoom here"))?;
        AppendMenuW(menu, MF_STRING, COPY_PATH as usize, w!("Copy &path"))?;
        if let Some(shell) = &shell {
            AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null())?;
            const CMF_NORMAL: u32 = 0;
            shell.QueryContextMenu(menu, 2 + 1, FIRST_SHELL, LAST_SHELL, CMF_NORMAL).ok()?;
        }
        OPEN_MENU.set(shell.clone());

        let mut at = POINT::default();
        GetCursorPos(&mut at)?;
        let main_window = GetForegroundWindow();
        // Without this the menu would not close on a click elsewhere.
        let _ = SetForegroundWindow(window);
        let flags = (TPM_RETURNCMD | TPM_RIGHTBUTTON).0;
        let command = TrackPopupMenuEx(menu, flags, at.x, at.y, window, None).0 as u32;
        let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = SetForegroundWindow(main_window);

        let choice = match (command, &shell) {
            (0, _) => Ok(Choice::Nothing),
            (ZOOM, _) => Ok(Choice::Zoom),
            (COPY_PATH, _) => Ok(Choice::CopyPath),
            (command, Some(shell)) => {
                const CMIC_MASK_UNICODE: u32 = 0x4000;
                const CMIC_MASK_PTINVOKE: u32 = 0x2000_0000;
                let verb = (command - FIRST_SHELL) as usize;
                let info = CMINVOKECOMMANDINFOEX {
                    cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                    fMask: CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE,
                    hwnd: main_window,
                    // Small values are command numbers instead of pointers.
                    lpVerb: PCSTR(verb as *const u8),
                    lpVerbW: PCWSTR(verb as *const u16),
                    nShow: SW_SHOWNORMAL.0,
                    ptInvoke: at,
                    ..Default::default()
                };
                let info = (&raw const info).cast::<CMINVOKECOMMANDINFO>();
                shell.InvokeCommand(info).map(|()| Choice::Nothing)
            }
            _ => Ok(Choice::Nothing),
        };
        OPEN_MENU.set(None);
        let _ = DestroyMenu(menu);
        choice
    }
}

/// # Safety
/// Must run on a thread with OLE initialized.
unsafe fn context_menu(window: HWND, path: &str) -> Result<IContextMenu> {
    let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
    unsafe {
        let mut item: *mut ITEMIDLIST = std::ptr::null_mut();
        SHParseDisplayName(PCWSTR(path.as_ptr()), None, &mut item, 0, None)?;
        // Points into `item`, so it must not be freed on its own.
        let mut child: *mut ITEMIDLIST = std::ptr::null_mut();
        let menu = SHBindToParent::<IShellFolder>(item, Some(&mut child))
            .and_then(|folder| folder.GetUIObjectOf(window, &[child.cast_const()], None));
        CoTaskMemFree(Some(item.cast()));
        menu
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if matches!(message, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
        // Cloned, since handling the message may send another one.
        let menu = OPEN_MENU.with_borrow(Clone::clone);
        // SAFETY: the message is passed on unchanged to the menu it is for.
        unsafe {
            if let Some(menu) = menu.as_ref().and_then(|m| m.cast::<IContextMenu3>().ok()) {
                let mut result = LRESULT(0);
                if menu.HandleMenuMsg2(message, wparam, lparam, Some(&mut result)).is_ok() {
                    return result;
                }
            } else if let Some(menu) = menu.and_then(|m| m.cast::<IContextMenu2>().ok())
                && menu.HandleMenuMsg(message, wparam, lparam).is_ok()
            {
                return LRESULT(if message == WM_INITMENUPOPUP { 0 } else { 1 });
            }
        }
    }
    // SAFETY: default handling of a message for our own window.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use windows::Win32::UI::WindowsAndMessaging::GetMenuItemCount;

    use super::*;

    #[test]
    fn explorer_offers_commands_for_files_and_drives() {
        // SAFETY: everything stays on this thread, and no command is run.
        unsafe {
            OleInitialize(None).unwrap();
            for path in [r"C:\Windows\explorer.exe", r"C:\Windows", r"C:\"] {
                let shell = context_menu(HWND::default(), path).unwrap();
                let menu = CreatePopupMenu().unwrap();
                shell.QueryContextMenu(menu, 0, FIRST_SHELL, LAST_SHELL, 0).ok().unwrap();
                assert!(GetMenuItemCount(Some(menu)) > 3, "{path}");
                DestroyMenu(menu).unwrap();
            }
            assert!(context_menu(HWND::default(), r"C:\does not exist").is_err());
        }
    }
}
