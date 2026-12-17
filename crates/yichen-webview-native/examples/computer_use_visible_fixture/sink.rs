use std::cell::Cell;
use std::io::{self, Write};

use windows::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::{COLOR_WINDOW, ClientToScreen, HBRUSH},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
        Input::{
            Ime::{ImmDisableIME, ImmGetVirtualKey},
            KeyboardAndMouse::{
                GetKeyState, VK_LEFT, VK_LSHIFT, VK_PACKET, VK_PROCESSKEY, VK_RSHIFT, VK_SHIFT,
            },
        },
        WindowsAndMessaging::{
            CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect,
            GetForegroundWindow, GetMessageExtraInfo, GetMessageW, GetSystemMetrics, GetWindowRect,
            HWND_TOPMOST, MSG, PostQuitMessage, RegisterClassW, SM_CXSCREEN, SM_CYSCREEN, SW_HIDE,
            SW_SHOW, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetForegroundWindow,
            SetWindowPos, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_CHAR, WM_CLOSE,
            WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
            WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WNDCLASSW,
            WS_BORDER, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW, WS_POPUP,
        },
    },
};
use windows::core::{PCWSTR, w};
use yichen_webview_native::computer_use::{
    INTERACTIVE_FIXTURE_EVENT_TAG, interactive_fixture_desktop_available,
};

pub const OCCLUDE: u32 = WM_APP + 1;
pub const SWITCH_FOCUS: u32 = WM_APP + 2;
pub const HIDE_DECOY: u32 = WM_APP + 3;
pub const MOVE_WINDOW: u32 = WM_APP + 4;
pub const RESTORE_FOCUS: u32 = WM_APP + 5;
const CLASS: PCWSTR = w!("YiChenDisposableCUNativeSinkV1");
const WIDTH: i32 = 640;
const HEIGHT: i32 = 420;

thread_local! {
    static DECOY: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    static TAGGED_TEXT_PACKETS: Cell<u32> = const { Cell::new(0) };
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var("YICHEN_CU_OWNED_SINK").as_deref() != Ok("confirmed")
        || !interactive_fixture_desktop_available()
    {
        return Err("The synthetic sink must be started by its approved probe".into());
    }
    let ime_mode = std::env::var("YICHEN_CU_OWNED_SINK_IME");
    let observe_letter = matches!(ime_mode.as_deref(), Ok("observe" | "disabled"));
    // SAFETY: only configure this disposable UI thread and create its two blank local windows.
    unsafe {
        if ime_mode.as_deref() == Ok("disabled") && !ImmDisableIME(0).as_bool() {
            return Err("Could not disable IME for the disposable sink UI thread".into());
        }
        if SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
            .0
            .is_null()
        {
            return Err("No per-monitor coordinates for synthetic sink".into());
        }
        let instance = HINSTANCE(GetModuleHandleW(PCWSTR::null())?.0);
        let screen_width = GetSystemMetrics(SM_CXSCREEN);
        let screen_height = GetSystemMetrics(SM_CYSCREEN);
        if screen_width <= WIDTH + 40 || screen_height <= HEIGHT + 80 {
            return Err("Primary screen too small for a fully visible synthetic target".into());
        }
        let class = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(input_sink),
            hInstance: instance,
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as isize as *mut _),
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err("Synthetic window class registration failed".into());
        }
        let x = (screen_width - WIDTH) / 2;
        let y = (screen_height - HEIGHT) / 2;
        let main = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            w!("YiChen CU synthetic target"),
            WS_OVERLAPPEDWINDOW,
            x,
            y,
            WIDTH,
            HEIGHT,
            None,
            None,
            Some(instance),
            None,
        )?;
        let decoy = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS,
            w!("YiChen CU synthetic decoy"),
            WS_POPUP | WS_BORDER,
            x + 70,
            y + 70,
            96,
            96,
            None,
            None,
            Some(instance),
            None,
        )?;
        DECOY.with(|slot| slot.set(decoy));
        let _ = ShowWindow(main, SW_SHOW);
        // Ask Windows to activate only our own user-approved fixture. The
        // production driver does not call SetForegroundWindow at all.
        let _ = SetForegroundWindow(main);
        emit(format_args!(
            "ready:{:x}:{:x}",
            main.0 as usize, decoy.0 as usize
        ));
        let mut msg = MSG::default();
        loop {
            let status = GetMessageW(&mut msg, None, 0, 0).0;
            if status < 0 {
                return Err("Synthetic message loop failed".into());
            }
            if status == 0 {
                break;
            }
            // ImmGetVirtualKey has to run on the owned HWND before TranslateMessage.
            // Never read or export an original key from an untagged physical event.
            if observe_letter
                && msg.hwnd == main
                && msg.message == WM_KEYDOWN
                && msg.wParam.0 == usize::from(VK_PROCESSKEY.0)
                && GetMessageExtraInfo().0 as usize == INTERACTIVE_FIXTURE_EVENT_TAG
            {
                if ImmGetVirtualKey(main) == u32::from(b'A') {
                    emit(format_args!("hotkey:a-down-processed-by-ime"));
                } else {
                    emit(format_args!(
                        "unexpected:tagged IME key was not the synthetic A"
                    ));
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

unsafe extern "system" fn input_sink(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CLOSE {
        // SAFETY: this fixture owns the current message loop and both HWNDs.
        unsafe { PostQuitMessage(0) };
        return LRESULT(0);
    }
    let decoy = DECOY.with(Cell::get);
    if !decoy.0.is_null() && hwnd != decoy {
        match msg {
            OCCLUDE => {
                let mut client = RECT::default();
                let mut origin = POINT::default();
                // SAFETY: exercise an overlapping but non-activating synthetic window.
                let ok = unsafe {
                    GetClientRect(hwnd, &mut client).is_ok()
                        && ClientToScreen(hwnd, &mut origin).as_bool()
                        && SetWindowPos(
                            decoy,
                            Some(HWND_TOPMOST),
                            origin.x + (client.right - client.left) / 2 - 36,
                            origin.y + (client.bottom - client.top) / 2 - 36,
                            74,
                            74,
                            SWP_NOACTIVATE | SWP_SHOWWINDOW,
                        )
                        .is_ok()
                        && GetForegroundWindow() == hwnd
                };
                emit(format_args!(
                    "{}",
                    if ok {
                        "occluded"
                    } else {
                        "unexpected:occlusion setup"
                    }
                ));
                return LRESULT(0);
            }
            SWITCH_FOCUS => {
                // SAFETY: transfer focus only between the two owned synthetic HWNDs.
                let ok = unsafe {
                    SetForegroundWindow(decoy).as_bool() && GetForegroundWindow() == decoy
                };
                emit(format_args!(
                    "{}",
                    if ok {
                        "switched"
                    } else {
                        "unexpected:focus setup"
                    }
                ));
                return LRESULT(0);
            }
            HIDE_DECOY => {
                // SAFETY: only this test-owned window is hidden, without activation.
                let _ = unsafe { ShowWindow(decoy, SW_HIDE) };
                emit(format_args!("decoy-hidden"));
                return LRESULT(0);
            }
            MOVE_WINDOW => {
                let mut rect = RECT::default();
                // SAFETY: move only the exact fixture window without changing focus or order.
                let ok = unsafe {
                    GetWindowRect(hwnd, &mut rect).is_ok()
                        && SetWindowPos(
                            hwnd,
                            None,
                            rect.left + 8,
                            rect.top + 8,
                            0,
                            0,
                            SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
                        )
                        .is_ok()
                        && GetForegroundWindow() == hwnd
                };
                emit(format_args!(
                    "{}",
                    if ok {
                        "target-moved"
                    } else {
                        "unexpected:target move setup"
                    }
                ));
                return LRESULT(0);
            }
            RESTORE_FOCUS => {
                // SAFETY: restore only the first of the two owned HWNDs after the focus-loss test.
                let ok = unsafe {
                    let _ = ShowWindow(decoy, SW_HIDE);
                    SetForegroundWindow(hwnd).as_bool() && GetForegroundWindow() == hwnd
                };
                emit(format_args!(
                    "{}",
                    if ok {
                        "restored"
                    } else {
                        "unexpected:focus restore"
                    }
                ));
                return LRESULT(0);
            }
            _ => {}
        }
    }
    // SAFETY: read only the current message's diagnostic tag on this own HWND.
    let tagged = unsafe { GetMessageExtraInfo().0 as usize == INTERACTIVE_FIXTURE_EVENT_TAG };
    if tagged && hwnd == decoy {
        emit(format_args!("unexpected:input reached the synthetic decoy"));
        return LRESULT(0);
    }
    match msg {
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP | WM_RBUTTONDOWN
        | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_MOUSEWHEEL => {
            if tagged {
                let action = match msg {
                    WM_MOUSEMOVE => "move",
                    WM_LBUTTONDOWN => "left",
                    WM_LBUTTONDBLCLK => "double-left",
                    WM_RBUTTONDOWN => "right",
                    WM_MBUTTONDOWN => "middle",
                    WM_MOUSEWHEEL if (wparam.0 >> 16) as i16 > 0 => "wheel+",
                    WM_MOUSEWHEEL => "wheel-",
                    _ => "",
                };
                if !action.is_empty() {
                    emit(format_args!("{action}"));
                }
            }
            // The receiver is inert: no menu, URL, clipboard, shell or editable data.
            LRESULT(0)
        }
        WM_KEYDOWN | WM_KEYUP => {
            if tagged && msg == WM_KEYDOWN && wparam.0 == usize::from(VK_PACKET.0) {
                TAGGED_TEXT_PACKETS.with(|count| count.set(count.get().saturating_add(1)));
            }
            if tagged {
                let phase = if msg == WM_KEYDOWN { "down" } else { "up" };
                if [VK_SHIFT, VK_LSHIFT, VK_RSHIFT]
                    .into_iter()
                    .any(|key| wparam.0 == usize::from(key.0))
                {
                    emit(format_args!("hotkey:shift-{phase}"));
                } else if wparam.0 == usize::from(VK_LEFT.0) || wparam.0 == usize::from(b'A') {
                    // SAFETY: read only Shift state for one of the tagged synthetic keys.
                    let shifted = if unsafe { GetKeyState(i32::from(VK_SHIFT.0)) } < 0 {
                        "shifted"
                    } else {
                        "unshifted"
                    };
                    let key = if wparam.0 == usize::from(b'A') {
                        "a"
                    } else {
                        "left"
                    };
                    emit(format_args!("hotkey:{key}-{phase}-{shifted}"));
                }
            }
            LRESULT(0)
        }
        WM_CHAR => {
            // TranslateMessage may not copy extra info to WM_CHAR. Correlate
            // to the previous tagged VK_PACKET, and only export our known sentinel.
            TAGGED_TEXT_PACKETS.with(|count| {
                if count.get() > 0 {
                    count.set(count.get() - 1);
                    match wparam.0 {
                        ch @ (0x0063 | 0x0075 | 0x0020 | 0x4e2d) => {
                            emit(format_args!("char:{ch:04x}"))
                        }
                        _ => emit(format_args!("unexpected:synthetic text differed")),
                    }
                }
            });
            LRESULT(0)
        }
        _ => {
            // SAFETY: default procedure for this exact owned WNDPROC call.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

fn emit(report: std::fmt::Arguments<'_>) {
    let mut output = io::stdout().lock();
    let _ = writeln!(output, "{report}");
    let _ = output.flush();
}
