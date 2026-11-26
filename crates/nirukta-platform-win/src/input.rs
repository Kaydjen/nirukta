//! Synthesized keyboard input. Rules learned the hard way: one `SendInput`
//! event per call with a few ms between events (batches are ignored by some
//! apps), `wVk` together with `wScan` but without the SCANCODE flag (keeps
//! working on non-US layouts), and never a lone Alt tap (it opens the menu bar).

use std::thread::sleep;
use std::time::{Duration, Instant};

use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MapVirtualKeyW, SendInput, VIRTUAL_KEY,
};

pub const VK_SHIFT: u16 = 0x10;
pub const VK_CONTROL: u16 = 0x11;
pub const VK_MENU: u16 = 0x12;
pub const VK_ESCAPE: u16 = 0x1B;
pub const VK_END: u16 = 0x23;
pub const VK_HOME: u16 = 0x24;
pub const VK_INSERT: u16 = 0x2D;
pub const VK_LWIN: u16 = 0x5B;
pub const VK_RWIN: u16 = 0x5C;
pub const VK_F24: u16 = 0x87;

/// Gap between two synthesized events.
pub const EVENT_GAP: Duration = Duration::from_millis(8);

const MODIFIERS: [u16; 6] = [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN, 0xA4 /* LMENU */];

fn is_extended(vk: u16) -> bool {
    matches!(vk, 0x21..=0x28 | 0x2D | 0x2E | VK_LWIN | VK_RWIN)
}

/// Whether `vk` is down right now.
pub fn is_down(vk: u16) -> bool {
    // SAFETY: plain query.
    unsafe { GetAsyncKeyState(i32::from(vk)) as u16 & 0x8000 != 0 }
}

/// Sends one key event.
pub fn key(vk: u16, up: bool) {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    if is_extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    // SAFETY: MapVirtualKeyW is a pure lookup.
    let scan = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) } as u16;
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    };
    // SAFETY: one fully initialized INPUT and its real size.
    unsafe {
        SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
    }
}

/// Presses `vks` in order, then releases them in reverse, one event at a time.
pub fn chord(vks: &[u16]) {
    for &vk in vks {
        key(vk, false);
        sleep(EVENT_GAP);
    }
    for &vk in vks.iter().rev() {
        key(vk, true);
        sleep(EVENT_GAP);
    }
}

/// Waits up to `natural` for the user to let go of Shift/Ctrl/Alt/Win, then
/// sends key-ups for whatever is still down and waits until they register.
pub fn release_modifiers(natural: Duration) {
    let started = Instant::now();
    while MODIFIERS.iter().any(|&m| is_down(m)) && started.elapsed() < natural {
        sleep(Duration::from_millis(5));
    }
    let held: Vec<u16> = MODIFIERS.iter().copied().filter(|&m| is_down(m)).collect();
    if held.is_empty() {
        return;
    }
    tracing::debug!(?held, "releasing held modifiers");
    for vk in held {
        key(vk, true);
        sleep(EVENT_GAP);
    }
    let started = Instant::now();
    while MODIFIERS.iter().any(|&m| is_down(m)) && started.elapsed() < Duration::from_millis(500) {
        sleep(Duration::from_millis(5));
    }
}
