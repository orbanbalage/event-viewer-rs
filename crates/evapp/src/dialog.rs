//! Dialogs without resource files: a template built in memory (`DLGTEMPLATE`), run with
//! `DialogBoxIndirectParamW`, and a `Handler` that reacts to its messages. Standard dialog behaviour (Tab, Enter,
//! Esc, the dialog font, DPI scaling) comes from Windows.

use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::*;
use windows::Win32::UI::Controls::NMHDR;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PCWSTR;

/// Sent to an open dialog when the engine has news (rows formatted, details loaded).
pub const WM_APP_REFRESH: u32 = WM_APP + 10;

pub const IDOK_: u16 = 1;
pub const IDCANCEL_: u16 = 2;

/// Common control styles, as plain numbers for templates.
pub const BUTTON: u32 = WS_TABSTOP.0;
pub const DEFBUTTON: u32 = WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32;
pub const CHECKBOX: u32 = WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32;
pub const RADIO: u32 = WS_TABSTOP.0 | BS_AUTORADIOBUTTON as u32;
pub const RADIO_FIRST: u32 = RADIO | WS_GROUP.0;
pub const EDIT: u32 = WS_TABSTOP.0 | WS_BORDER.0 | ES_AUTOHSCROLL as u32;
pub const EDIT_READONLY: u32 = EDIT | ES_READONLY as u32;
pub const MULTILINE: u32 = WS_TABSTOP.0
    | WS_BORDER.0
    | WS_VSCROLL.0
    | WS_HSCROLL.0
    | ES_MULTILINE as u32
    | ES_AUTOVSCROLL as u32
    | ES_AUTOHSCROLL as u32
    | ES_WANTRETURN as u32;
/// Plain text that can be selected and copied, without a box around it.
pub const TEXT: u32 = (ES_MULTILINE | ES_READONLY) as u32;
pub const COMBO_LIST: u32 = WS_TABSTOP.0 | WS_VSCROLL.0 | CBS_DROPDOWNLIST as u32;
pub const COMBO_EDIT: u32 =
    WS_TABSTOP.0 | WS_VSCROLL.0 | CBS_DROPDOWN as u32 | CBS_AUTOHSCROLL as u32;
pub const LABEL: u32 = 0;
pub const GROUP: u32 = BS_GROUPBOX as u32;

/// A dialog template being built. Coordinates are dialog units.
pub struct Template {
    words: Vec<u16>,
    count: u16,
}

fn push_str(words: &mut Vec<u16>, s: &str) {
    words.extend(s.encode_utf16());
    words.push(0);
}

fn push_u32(words: &mut Vec<u16>, v: u32) {
    words.push(v as u16);
    words.push((v >> 16) as u16);
}

impl Template {
    pub fn new(title: &str, cx: i16, cy: i16) -> Template {
        let style = DS_MODALFRAME as u32
            | DS_SETFONT as u32
            | DS_CENTER as u32
            | WS_POPUP.0
            | WS_CAPTION.0
            | WS_SYSMENU.0;
        let mut words = Vec::new();
        push_u32(&mut words, style);
        push_u32(&mut words, 0); // extended style
        words.push(0); // item count, patched in `build`
        for v in [0i16, 0, cx, cy] {
            words.push(v as u16);
        }
        words.push(0); // no menu
        words.push(0); // default class
        push_str(&mut words, title);
        words.push(9); // point size
        push_str(&mut words, "Segoe UI");
        Template { words, count: 0 }
    }

    /// Adds a control. `class` is a window class name ("BUTTON", "EDIT", "STATIC", "COMBOBOX", ...).
    #[allow(clippy::too_many_arguments)]
    pub fn item(
        &mut self,
        class: &str,
        text: &str,
        id: u16,
        style: u32,
        x: i16,
        y: i16,
        cx: i16,
        cy: i16,
    ) -> &mut Self {
        // Each item starts on a DWORD boundary.
        if self.words.len() % 2 == 1 {
            self.words.push(0);
        }
        push_u32(&mut self.words, style | WS_CHILD.0 | WS_VISIBLE.0);
        push_u32(&mut self.words, 0);
        for v in [x, y, cx, cy] {
            self.words.push(v as u16);
        }
        self.words.push(id);
        push_str(&mut self.words, class);
        push_str(&mut self.words, text);
        self.words.push(0); // no creation data
        self.count += 1;
        self
    }

    pub fn label(&mut self, text: &str, x: i16, y: i16, cx: i16, cy: i16) -> &mut Self {
        self.item("STATIC", text, 0xFFFF, LABEL, x, y, cx, cy)
    }

    pub fn button(&mut self, text: &str, id: u16, x: i16, y: i16, cx: i16) -> &mut Self {
        let style = if id == IDOK_ { DEFBUTTON } else { BUTTON };
        self.item("BUTTON", text, id, style, x, y, cx, 14)
    }

    /// The template as DWORD-aligned memory, as `DialogBoxIndirectParamW` requires.
    fn build(&self) -> Vec<u32> {
        let mut words = self.words.clone();
        words[4] = self.count;
        if words.len() % 2 == 1 {
            words.push(0);
        }
        words
            .chunks(2)
            .map(|c| c[0] as u32 | ((c[1] as u32) << 16))
            .collect()
    }
}

/// Reacts to a dialog's messages. Return `Some(code)` to close the dialog with that code.
pub trait Handler {
    fn init(&mut self, dlg: HWND);
    fn command(&mut self, dlg: HWND, id: u16, code: u16) -> Option<isize>;
    /// WM_NOTIFY from a control.
    fn notify(&mut self, _dlg: HWND, _id: usize, _code: u32) -> Option<isize> {
        None
    }
    /// `WM_APP_REFRESH`.
    fn refresh(&mut self, _dlg: HWND) {}
}

type Shared = Rc<RefCell<dyn Handler>>;

thread_local! {
    /// Open dialogs (innermost last) and their handlers. A new dialog has `None` until WM_INITDIALOG.
    static OPEN: RefCell<Vec<(Option<HWND>, Shared)>> = const { RefCell::new(Vec::new()) };
}

/// The innermost open dialog, if any.
pub fn top() -> Option<HWND> {
    OPEN.with(|o| o.borrow().last().and_then(|(h, _)| *h))
}

fn handler_for(dlg: HWND) -> Option<Shared> {
    OPEN.with(|o| {
        let mut open = o.borrow_mut();
        if let Some(entry) = open.iter().find(|(h, _)| *h == Some(dlg)) {
            return Some(entry.1.clone());
        }
        // The dialog being created: claim the newest entry without a window.
        let entry = open.iter_mut().rev().find(|(h, _)| h.is_none())?;
        entry.0 = Some(dlg);
        Some(entry.1.clone())
    })
}

/// Shows a modal dialog and returns the code it closed with (`IDCANCEL_` for Esc or the close box).
pub fn modal(owner: HWND, template: &Template, handler: Shared) -> isize {
    OPEN.with(|o| o.borrow_mut().push((None, handler)));
    let memory = template.build();
    // SAFETY: `memory` is a complete, DWORD-aligned DLGTEMPLATE that outlives the modal call, and `dlgproc`
    // matches DLGPROC.
    let result = unsafe {
        DialogBoxIndirectParamW(
            None,
            memory.as_ptr().cast(),
            Some(owner),
            Some(dlgproc),
            LPARAM(0),
        )
    };
    OPEN.with(|o| {
        o.borrow_mut().pop();
    });
    result
}

unsafe extern "system" fn dlgproc(dlg: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    // A panic must not unwind into Windows; the panic hook has already reported it.
    std::panic::catch_unwind(|| handle(dlg, msg, wparam, lparam)).unwrap_or(0)
}

fn handle(dlg: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    let Some(h) = handler_for(dlg) else {
        return 0;
    };
    // Controls send notifications while we change them from inside a handler; those nested calls are dropped.
    let Ok(mut h) = h.try_borrow_mut() else {
        return 0;
    };
    let close = match msg {
        WM_INITDIALOG => {
            h.init(dlg);
            return 1;
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as u16;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u16;
            match h.command(dlg, id, code) {
                Some(c) => Some(c),
                None if id == IDCANCEL_ => Some(IDCANCEL_ as isize),
                None => None,
            }
        }
        WM_NOTIFY => {
            // SAFETY: for WM_NOTIFY, `lparam` points to an NMHDR the sending control keeps alive during the call.
            let hdr = unsafe { &*(lparam.0 as *const NMHDR) };
            h.notify(dlg, hdr.idFrom, hdr.code)
        }
        WM_APP_REFRESH => {
            h.refresh(dlg);
            None
        }
        WM_CLOSE => Some(IDCANCEL_ as isize),
        _ => return 0,
    };
    if let Some(code) = close {
        // SAFETY: `dlg` is the live dialog this message is for.
        unsafe {
            let _ = EndDialog(dlg, code);
        }
    }
    1
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn item(dlg: HWND, id: u16) -> HWND {
    // SAFETY: `dlg` is a live dialog; a missing control gives a null handle, which later calls ignore.
    unsafe { GetDlgItem(Some(dlg), id as i32).unwrap_or_default() }
}

pub fn send(h: HWND, msg: u32, w: usize, l: isize) -> isize {
    // SAFETY: callers pass only integer arguments, or pointers to locals that outlive this synchronous call.
    unsafe { SendMessageW(h, msg, Some(WPARAM(w)), Some(LPARAM(l))).0 }
}

pub fn get_text(dlg: HWND, id: u16) -> String {
    let h = item(dlg, id);
    // SAFETY: `h` is a control of the live dialog (or null, giving 0); the buffer is passed as a slice.
    unsafe {
        let len = GetWindowTextLengthW(h).max(0) as usize;
        let mut buf = vec![0u16; len + 1];
        let n = GetDlgItemTextW(dlg, id as i32, &mut buf) as usize;
        String::from_utf16_lossy(&buf[..n.min(len)])
    }
}

pub fn set_text(dlg: HWND, id: u16, text: &str) {
    let t = wide(&text.replace("\r\n", "\n").replace('\n', "\r\n"));
    // SAFETY: `t` is NUL-terminated and outlives the call; the control copies it.
    unsafe {
        let _ = SetDlgItemTextW(dlg, id as i32, PCWSTR(t.as_ptr()));
    }
}

/// Puts the text after a tab in a multi-line edit box at one column, wide enough for our longest label.
pub fn set_label_column(edit: HWND) {
    const EM_SETTABSTOPS: u32 = 0x00CB;
    let stop: u32 = 64; // dialog units
    send(edit, EM_SETTABSTOPS, 1, std::ptr::from_ref(&stop) as isize);
}

/// Grey hint text shown in an empty edit or combo box until the user types (like `<All Users>`).
pub fn set_cue(dlg: HWND, id: u16, text: &str) {
    const EM_SETCUEBANNER: u32 = 0x1501;
    const CB_SETCUEBANNER: u32 = 0x1703;
    let h = item(dlg, id);
    let t = wide(text);
    let combo = class_name(h).eq_ignore_ascii_case("ComboBox");
    let (msg, w) = if combo {
        (CB_SETCUEBANNER, 0)
    } else {
        // wParam 1: keep showing the hint while the empty box has focus, until something is typed.
        (EM_SETCUEBANNER, 1)
    };
    send(h, msg, w, t.as_ptr() as isize);
}

fn class_name(h: HWND) -> String {
    let mut buf = [0u16; 64];
    // SAFETY: `buf` is a writable slice; the windows crate passes its length.
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..(n.max(0) as usize).min(buf.len())])
}

pub fn checked(dlg: HWND, id: u16) -> bool {
    send(item(dlg, id), BM_GETCHECK, 0, 0) == 1
}

pub fn set_checked(dlg: HWND, id: u16, on: bool) {
    send(item(dlg, id), BM_SETCHECK, on as usize, 0);
}

pub fn enable(dlg: HWND, id: u16, on: bool) {
    // SAFETY: `item` returns a control of the live dialog (or null, which EnableWindow ignores).
    unsafe {
        let _ = EnableWindow(item(dlg, id), on);
    }
}

pub fn has_focus(dlg: HWND, id: u16) -> bool {
    // SAFETY: no arguments; the handle is only compared.
    unsafe { GetFocus() == item(dlg, id) }
}

/// Moves the focus the way Tab does, so the default button follows.
pub fn focus(dlg: HWND, id: u16) {
    send(dlg, WM_NEXTDLGCTL, item(dlg, id).0 as usize, 1);
}

pub fn combo_add(dlg: HWND, id: u16, text: &str) {
    let t = wide(text);
    send(item(dlg, id), CB_ADDSTRING, 0, t.as_ptr() as isize);
}

pub fn combo_selected(dlg: HWND, id: u16) -> Option<usize> {
    let i = send(item(dlg, id), CB_GETCURSEL, 0, 0);
    (i >= 0).then_some(i as usize)
}

pub fn combo_select(dlg: HWND, id: u16, index: usize) {
    send(item(dlg, id), CB_SETCURSEL, index, 0);
}

/// A message box owned by `owner`. Returns the button pressed.
pub fn message(owner: HWND, text: &str, title: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    let t = wide(text);
    let c = wide(title);
    // SAFETY: both strings are NUL-terminated and outlive the modal call.
    unsafe { MessageBoxW(Some(owner), PCWSTR(t.as_ptr()), PCWSTR(c.as_ptr()), style) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_is_dword_aligned_with_patched_count() {
        let mut t = Template::new("T", 100, 50);
        t.label("x", 0, 0, 10, 10).button("OK", IDOK_, 0, 20, 40);
        let m = t.build();
        // Item count is the 5th WORD: the low half of the 3rd DWORD.
        assert_eq!(m[2] & 0xFFFF, 2);
    }
}
