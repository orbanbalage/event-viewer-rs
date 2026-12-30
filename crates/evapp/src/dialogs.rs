//! The app's dialogs: Filter Current Log / Create Custom View, Find, Add/Remove Columns, Event Properties and Log
//! Properties. Each takes plain inputs and returns plain outputs; the app does the work.

use crate::dialog::*;
use crate::timefmt::{from_local_systemtime, local_date_time, to_local_systemtime};
use evcore::filter::{LOGGED_CHOICES, Logged, Names, STANDARD_KEYWORDS, split_list};
use evcore::model::FILTER_LEVELS;
use evcore::modern::{LogProperties, Retention};
use evcore::task::EventTask;
use evcore::{Column, Filter};
use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, SYSTEMTIME};
use windows::Win32::UI::Controls::{
    DTM_GETSYSTEMTIME, DTM_SETFORMATW, DTM_SETSYSTEMTIME, GDT_VALID,
};
use windows::Win32::UI::WindowsAndMessaging::{BN_CLICKED, CBN_SELCHANGE, MB_ICONWARNING, MB_OK};

// ---------------------------------------------------------------------------------------------------------------
// Filter Current Log / Create Custom View

const F_LOGGED: u16 = 100;
const F_FROM: u16 = 101;
const F_TO: u16 = 102;
const F_LEVEL: u16 = 110; // ..=114, in FILTER_LEVELS order
const F_SOURCES: u16 = 120;
const F_IDS: u16 = 121;
const F_TASKS: u16 = 122;
const F_KEYWORDS: u16 = 123;
const F_USERS: u16 = 124;
const F_COMPUTERS: u16 = 125;
const F_MANUAL: u16 = 130;
const F_XML: u16 = 131;
const F_CLEAR: u16 = 140;
const F_NAME: u16 = 150;
const F_DESC: u16 = 151;
const F_LOGS: u16 = 152;

/// Event levels and column names with their access keys. The letters are unique within the dialog that shows them.
fn key_label(name: &str) -> &str {
    match name {
        "Critical" => "&Critical",
        "Warning" => "&Warning",
        "Verbose" => "Ver&bose",
        "Error" => "Err&or",
        "Information" => "&Information",
        "Level" => "&Level",
        "Date and Time" => "&Date and Time",
        "Source" => "&Source",
        "Event ID" => "&Event ID",
        "Task Category" => "&Task Category",
        "User" => "&User",
        "Operational Code" => "&Operational Code",
        "Log" => "Lo&g",
        "Computer" => "&Computer",
        "Process ID" => "&Process ID",
        "Thread ID" => "T&hread ID",
        "Keywords" => "&Keywords",
        "Record ID" => "&Record ID",
        other => other,
    }
}

const ALL_IDS: &str = "<All Event IDs>";
const ALL_USERS: &str = "<All Users>";
const ALL_COMPUTERS: &str = "<All Computers>";

/// What the Filter dialog starts with.
pub struct FilterInput {
    pub filter: Filter,
    /// A filter typed as XML, shown with "Edit query manually" ticked.
    pub manual: Option<String>,
    /// Logs the filter applies to (channel names or `file://` paths), for the generated XML.
    pub paths: Vec<String>,
    /// Provider names offered in Event sources.
    pub sources: Vec<String>,
    /// For Create/Edit Custom View: name, description and logs (comma-separated).
    pub view: Option<(String, String, String)>,
    /// The SIDs and task numbers for the names typed in the boxes, for the XML.
    pub names: Rc<dyn Fn(&Filter) -> Names>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FilterResult {
    Fields(Filter),
    Query(String),
}

pub struct FilterOutput {
    pub result: FilterResult,
    pub view: Option<(String, String, Vec<String>)>,
}

struct FilterDlg {
    input: FilterInput,
    output: Option<FilterOutput>,
}

fn set_picker(dlg: HWND, id: u16, ft: Option<u64>) {
    let h = item(dlg, id);
    let fmt = wide("yyyy'-'MM'-'dd HH':'mm':'ss");
    send(h, DTM_SETFORMATW, 0, fmt.as_ptr() as isize);
    let ft = ft.unwrap_or_else(evcore::engine::now_filetime);
    let st = to_local_systemtime(ft);
    send(
        h,
        DTM_SETSYSTEMTIME,
        GDT_VALID.0 as usize,
        std::ptr::from_ref(&st) as isize,
    );
}

fn get_picker(dlg: HWND, id: u16) -> Option<u64> {
    let mut st = SYSTEMTIME::default();
    let r = send(
        item(dlg, id),
        DTM_GETSYSTEMTIME,
        0,
        std::ptr::from_mut(&mut st) as isize,
    );
    if r != GDT_VALID.0 as isize {
        return None;
    }
    from_local_systemtime(&st)
}

impl FilterDlg {
    fn fill(&self, dlg: HWND, f: &Filter) {
        let logged = match f.logged {
            Logged::AnyTime => 0,
            Logged::LastHours(h) => LOGGED_CHOICES
                .iter()
                .position(|(_, x)| *x == h)
                .map(|i| i + 1)
                .unwrap_or(0),
            Logged::Range { .. } => LOGGED_CHOICES.len() + 1,
        };
        combo_select(dlg, F_LOGGED, logged);
        let (from, to) = match f.logged {
            Logged::Range { from, to } => (from, to),
            _ => (None, None),
        };
        set_picker(dlg, F_FROM, from);
        set_picker(dlg, F_TO, to);
        for (i, (level, _)) in FILTER_LEVELS.iter().enumerate() {
            set_checked(dlg, F_LEVEL + i as u16, f.levels.contains(level));
        }
        // Empty boxes show grey hints (`<All Users>` and so on) that go away as soon as you type.
        set_text(dlg, F_SOURCES, &f.sources.join(","));
        set_text(dlg, F_IDS, f.event_ids.trim());
        set_text(dlg, F_TASKS, &f.tasks.join(","));
        set_text(dlg, F_KEYWORDS, &f.keywords.join(","));
        set_text(dlg, F_USERS, &f.users.join(","));
        set_text(dlg, F_COMPUTERS, &f.computers.join(","));
        self.enable_fields(dlg);
    }

    fn read(&self, dlg: HWND) -> Filter {
        let logged = match combo_selected(dlg, F_LOGGED).unwrap_or(0) {
            0 => Logged::AnyTime,
            i if i <= LOGGED_CHOICES.len() => Logged::LastHours(LOGGED_CHOICES[i - 1].1),
            _ => Logged::Range {
                from: get_picker(dlg, F_FROM),
                to: get_picker(dlg, F_TO),
            },
        };
        let list = |id: u16, all: &str| {
            let t = get_text(dlg, id);
            if t.trim() == all {
                Vec::new()
            } else {
                split_list(&t)
            }
        };
        let ids = get_text(dlg, F_IDS);
        Filter {
            logged,
            levels: FILTER_LEVELS
                .iter()
                .enumerate()
                .filter(|(i, _)| checked(dlg, F_LEVEL + *i as u16))
                .map(|(_, (l, _))| *l)
                .collect(),
            event_ids: if ids.trim() == ALL_IDS {
                String::new()
            } else {
                ids.trim().to_string()
            },
            sources: list(F_SOURCES, ""),
            tasks: list(F_TASKS, ""),
            keywords: list(F_KEYWORDS, ""),
            users: list(F_USERS, ALL_USERS),
            computers: list(F_COMPUTERS, ALL_COMPUTERS),
        }
    }

    fn paths(&self, dlg: HWND) -> Vec<String> {
        if self.input.view.is_some() {
            split_list(&get_text(dlg, F_LOGS))
        } else {
            self.input.paths.clone()
        }
    }

    fn enable_fields(&self, dlg: HWND) {
        let manual = checked(dlg, F_MANUAL);
        let custom = combo_selected(dlg, F_LOGGED) == Some(LOGGED_CHOICES.len() + 1);
        for id in [
            F_LOGGED,
            F_SOURCES,
            F_IDS,
            F_TASKS,
            F_KEYWORDS,
            F_USERS,
            F_COMPUTERS,
        ]
        .into_iter()
        .chain((0..FILTER_LEVELS.len() as u16).map(|i| F_LEVEL + i))
        {
            enable(dlg, id, !manual);
        }
        enable(dlg, F_FROM, !manual && custom);
        enable(dlg, F_TO, !manual && custom);
        enable(dlg, F_XML, manual);
        if self.input.view.is_some() {
            enable(dlg, F_LOGS, !manual);
        }
    }
}

impl Handler for FilterDlg {
    fn init(&mut self, dlg: HWND) {
        combo_add(dlg, F_LOGGED, "Any time");
        for (label, _) in LOGGED_CHOICES {
            combo_add(dlg, F_LOGGED, label);
        }
        combo_add(dlg, F_LOGGED, "Custom range");
        for (id, cue) in [
            (F_SOURCES, "<All Event Sources>"),
            (F_IDS, ALL_IDS),
            (F_TASKS, "<All Task Categories>"),
            (F_KEYWORDS, "<All Keywords>"),
            (F_USERS, ALL_USERS),
            (F_COMPUTERS, ALL_COMPUTERS),
        ] {
            set_cue(dlg, id, cue);
        }
        for s in &self.input.sources {
            combo_add(dlg, F_SOURCES, s);
        }
        for (k, _) in STANDARD_KEYWORDS {
            combo_add(dlg, F_KEYWORDS, k);
        }
        if let Some((name, desc, logs)) = &self.input.view {
            set_text(dlg, F_NAME, name);
            set_text(dlg, F_DESC, desc);
            set_text(dlg, F_LOGS, logs);
        }
        let f = self.input.filter.clone();
        self.fill(dlg, &f);
        if let Some(q) = &self.input.manual {
            set_checked(dlg, F_MANUAL, true);
            set_text(dlg, F_XML, q);
        }
        self.enable_fields(dlg);
    }

    fn command(&mut self, dlg: HWND, id: u16, code: u16) -> Option<isize> {
        match id {
            F_LOGGED if code == CBN_SELCHANGE as u16 => self.enable_fields(dlg),
            F_MANUAL if code == BN_CLICKED as u16 => {
                if checked(dlg, F_MANUAL) && get_text(dlg, F_XML).trim().is_empty() {
                    let f = self.read(dlg);
                    let names = (self.input.names)(&f);
                    set_text(dlg, F_XML, &f.query_list(&self.paths(dlg), &names));
                }
                self.enable_fields(dlg);
            }
            F_CLEAR => {
                set_checked(dlg, F_MANUAL, false);
                set_text(dlg, F_XML, "");
                self.fill(dlg, &Filter::default());
            }
            IDOK_ => {
                let view = self.input.view.as_ref().map(|_| {
                    (
                        get_text(dlg, F_NAME).trim().to_string(),
                        get_text(dlg, F_DESC).trim().to_string(),
                        split_list(&get_text(dlg, F_LOGS)),
                    )
                });
                if let Some((name, _, logs)) = &view {
                    let problem = if name.is_empty() {
                        Some("Type a name for the custom view.")
                    } else if logs.is_empty() && !checked(dlg, F_MANUAL) {
                        Some("Type at least one log name, like System or Application.")
                    } else {
                        None
                    };
                    if let Some(p) = problem {
                        message(dlg, p, "Custom View", MB_OK | MB_ICONWARNING);
                        return None;
                    }
                }
                let result = if checked(dlg, F_MANUAL) {
                    let q = get_text(dlg, F_XML);
                    if q.trim().is_empty() {
                        message(
                            dlg,
                            "Type an XPath query or a <QueryList>.",
                            "Filter",
                            MB_OK | MB_ICONWARNING,
                        );
                        return None;
                    }
                    FilterResult::Query(q.trim().to_string())
                } else {
                    let f = self.read(dlg);
                    if let Err(e) = f.validate() {
                        message(dlg, &e, "Filter", MB_OK | MB_ICONWARNING);
                        return None;
                    }
                    // A custom view is a query, so it needs a SID or task number for every name typed.
                    let missing = match &view {
                        Some(_) => f.unresolved(&(self.input.names)(&f)),
                        None => Vec::new(),
                    };
                    if !missing.is_empty() {
                        let text = format!(
                            "The open log has no task category or user named {}, and Windows doesn't know \
                             such a user.\n\nType the task category number or the user's SID instead, or \
                             open a log that has them first.",
                            missing.join(", ")
                        );
                        message(dlg, &text, "Custom View", MB_OK | MB_ICONWARNING);
                        return None;
                    }
                    FilterResult::Fields(f)
                };
                self.output = Some(FilterOutput { result, view });
                return Some(IDOK_ as isize);
            }
            _ => {}
        }
        None
    }
}

/// Shows Filter Current Log (or Create/Edit Custom View when `input.view` is set).
pub fn filter(owner: HWND, input: FilterInput) -> Option<FilterOutput> {
    let is_view = input.view.is_some();
    let title = if is_view {
        "Custom View"
    } else {
        "Filter Current Log"
    };
    let top: i16 = if is_view { 58 } else { 7 };
    let mut t = Template::new(title, 330, top + 271);
    if is_view {
        t.label("&Name:", 7, 9, 60, 10)
            .item("EDIT", "", F_NAME, EDIT, 75, 7, 248, 13)
            .label("&Description:", 7, 25, 60, 10)
            .item("EDIT", "", F_DESC, EDIT, 75, 23, 248, 13)
            .label("&Logs (comma-separated):", 7, 41, 66, 18)
            .item("EDIT", "", F_LOGS, EDIT, 75, 39, 248, 13);
    }
    let y = top;
    t.label("Lo&gged:", 7, y + 2, 60, 10)
        .item("COMBOBOX", "", F_LOGGED, COMBO_LIST, 75, y, 120, 120)
        .label("&From:", 75, y + 19, 22, 10)
        .item(
            "SysDateTimePick32",
            "",
            F_FROM,
            WS_TABSTOP_,
            98,
            y + 17,
            95,
            13,
        )
        .label("&To:", 203, y + 19, 14, 10)
        .item(
            "SysDateTimePick32",
            "",
            F_TO,
            WS_TABSTOP_,
            218,
            y + 17,
            95,
            13,
        )
        .label("Event level:", 7, y + 37, 60, 10);
    let cols = [75i16, 145, 215];
    for (i, (_, label)) in FILTER_LEVELS.iter().enumerate() {
        let (cx, cy) = (cols[i % 3], y + 36 + (i / 3) as i16 * 12);
        t.item(
            "BUTTON",
            key_label(label),
            F_LEVEL + i as u16,
            CHECKBOX,
            cx,
            cy,
            65,
            10,
        );
    }
    let y = y + 64;
    t.label("Event &sources:", 7, y + 2, 66, 10)
        .item("COMBOBOX", "", F_SOURCES, COMBO_EDIT, 75, y, 248, 120)
        .label("&Event IDs:", 7, y + 20, 66, 10)
        .item("EDIT", "", F_IDS, EDIT, 75, y + 18, 248, 13)
        .label(
            "Example: 1,3,5-99,-76  (ranges allowed; a minus sign excludes)",
            75,
            y + 33,
            248,
            10,
        )
        .label("T&ask category:", 7, y + 49, 66, 10)
        .item("EDIT", "", F_TASKS, EDIT, 75, y + 47, 248, 13)
        .label("&Keywords:", 7, y + 65, 66, 10)
        .item("COMBOBOX", "", F_KEYWORDS, COMBO_EDIT, 75, y + 63, 248, 120)
        .label("&User:", 7, y + 81, 66, 10)
        .item("EDIT", "", F_USERS, EDIT, 75, y + 79, 248, 13)
        .label("Com&puter(s):", 7, y + 97, 66, 10)
        .item("EDIT", "", F_COMPUTERS, EDIT, 75, y + 95, 248, 13)
        .item(
            "BUTTON",
            "Edit query &manually (XML)",
            F_MANUAL,
            CHECKBOX,
            7,
            y + 115,
            200,
            10,
        )
        .item("EDIT", "", F_XML, MULTILINE, 7, y + 128, 316, 52);
    let by = y + 186;
    t.button("Clea&r", F_CLEAR, 7, by, 50)
        .button("OK", IDOK_, 219, by, 50)
        .button("Cancel", IDCANCEL_, 273, by, 50);
    let h = Rc::new(RefCell::new(FilterDlg {
        input,
        output: None,
    }));
    modal(owner, &t, h.clone());
    h.borrow_mut().output.take()
}

const WS_TABSTOP_: u32 = windows::Win32::UI::WindowsAndMessaging::WS_TABSTOP.0;

// ---------------------------------------------------------------------------------------------------------------
// Find

const FIND_TEXT: u16 = 100;
const FIND_UP: u16 = 101;
const FIND_DOWN: u16 = 102;

struct FindDlg {
    text: String,
    down: bool,
    ok: bool,
}

impl Handler for FindDlg {
    fn init(&mut self, dlg: HWND) {
        set_text(dlg, FIND_TEXT, &self.text);
        set_checked(dlg, if self.down { FIND_DOWN } else { FIND_UP }, true);
    }
    fn command(&mut self, dlg: HWND, id: u16, _code: u16) -> Option<isize> {
        if id == IDOK_ {
            self.text = get_text(dlg, FIND_TEXT);
            self.down = checked(dlg, FIND_DOWN);
            self.ok = !self.text.trim().is_empty();
            return Some(IDOK_ as isize);
        }
        None
    }
}

/// Asks what to find. Returns (text, search down).
pub fn find(owner: HWND, text: &str, down: bool) -> Option<(String, bool)> {
    let mut t = Template::new("Find", 260, 62);
    t.label("Fi&nd what:", 7, 9, 45, 10)
        .item("EDIT", "", FIND_TEXT, EDIT, 55, 7, 145, 13)
        .item("BUTTON", "Direction", 0xFFFF, GROUP, 55, 24, 100, 30)
        .item("BUTTON", "&Up", FIND_UP, RADIO_FIRST, 62, 36, 35, 10)
        .item("BUTTON", "&Down", FIND_DOWN, RADIO, 105, 36, 40, 10)
        .button("Find Next", IDOK_, 205, 7, 50)
        .button("Cancel", IDCANCEL_, 205, 25, 50);
    let h = Rc::new(RefCell::new(FindDlg {
        text: text.to_string(),
        down,
        ok: false,
    }));
    modal(owner, &t, h.clone());
    let h = h.borrow();
    h.ok.then(|| (h.text.clone(), h.down))
}

// ---------------------------------------------------------------------------------------------------------------
// Attach Task To This Event

const T_NAME: u16 = 100;
const T_DESC: u16 = 101;
const T_PROGRAM: u16 = 102;
const T_BROWSE: u16 = 103;
const T_ARGS: u16 = 104;
const T_DIR: u16 = 105;

struct TaskDlg {
    task: EventTask,
    browse: fn(HWND) -> Option<String>,
    ok: bool,
}

impl Handler for TaskDlg {
    fn init(&mut self, dlg: HWND) {
        set_text(dlg, T_NAME, &self.task.name);
    }
    fn command(&mut self, dlg: HWND, id: u16, _code: u16) -> Option<isize> {
        match id {
            T_BROWSE => {
                if let Some(path) = (self.browse)(dlg) {
                    set_text(dlg, T_PROGRAM, &path);
                }
            }
            IDOK_ => {
                self.task.name = get_text(dlg, T_NAME);
                self.task.description = get_text(dlg, T_DESC);
                self.task.program = get_text(dlg, T_PROGRAM);
                self.task.arguments = get_text(dlg, T_ARGS);
                self.task.directory = get_text(dlg, T_DIR);
                if let Some(p) = self.task.problem() {
                    message(dlg, p, "Attach Task", MB_OK | MB_ICONWARNING);
                    return None;
                }
                self.ok = true;
                return Some(IDOK_ as isize);
            }
            _ => {}
        }
        None
    }
}

/// Asks which program to start when the event in `task` is logged again.
pub fn attach_task(
    owner: HWND,
    task: EventTask,
    browse: fn(HWND) -> Option<String>,
) -> Option<EventTask> {
    let mut t = Template::new("Attach Task To This Event", 300, 160);
    let trigger = format!(
        "Starts a program each time event {} from {} is logged in {}.",
        task.event_id, task.provider, task.channel
    )
    // A single & would underline the next letter.
    .replace('&', "&&");
    t.label(&trigger, 7, 7, 286, 18)
        .label("&Name:", 7, 32, 70, 10)
        .item("EDIT", "", T_NAME, EDIT, 80, 30, 213, 13)
        .label("&Description:", 7, 50, 70, 10)
        .item("EDIT", "", T_DESC, EDIT, 80, 48, 213, 13)
        .label("&Program or script:", 7, 68, 70, 10)
        .item("EDIT", "", T_PROGRAM, EDIT, 80, 66, 158, 13)
        .button("&Browse...", T_BROWSE, 243, 65, 50)
        .label("&Arguments:", 7, 86, 70, 10)
        .item("EDIT", "", T_ARGS, EDIT, 80, 84, 213, 13)
        .label("&Start in:", 7, 104, 70, 10)
        .item("EDIT", "", T_DIR, EDIT, 80, 102, 213, 13)
        .label(
            "It runs as you, while you are signed in. Change or delete it later in Task Scheduler, under Event \
             Viewer Tasks.",
            7,
            120,
            286,
            18,
        )
        .button("Create", IDOK_, 189, 139, 50)
        .button("Cancel", IDCANCEL_, 243, 139, 50);
    let h = Rc::new(RefCell::new(TaskDlg {
        task,
        browse,
        ok: false,
    }));
    modal(owner, &t, h.clone());
    let h = h.borrow();
    h.ok.then(|| h.task.clone())
}

// ---------------------------------------------------------------------------------------------------------------
// Add/Remove Columns

const COL_FIRST: u16 = 100;
const COL_DEFAULTS: u16 = 200;

struct ColumnsDlg {
    current: Vec<Column>,
    result: Option<Vec<Column>>,
}

impl Handler for ColumnsDlg {
    fn init(&mut self, dlg: HWND) {
        for (i, c) in Column::ALL.iter().enumerate() {
            set_checked(dlg, COL_FIRST + i as u16, self.current.contains(c));
        }
    }
    fn command(&mut self, dlg: HWND, id: u16, _code: u16) -> Option<isize> {
        match id {
            COL_DEFAULTS => {
                for (i, c) in Column::ALL.iter().enumerate() {
                    set_checked(dlg, COL_FIRST + i as u16, Column::DEFAULT.contains(c));
                }
                None
            }
            IDOK_ => {
                let on: Vec<Column> = Column::ALL
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| checked(dlg, COL_FIRST + *i as u16))
                    .map(|(_, c)| *c)
                    .collect();
                if on.is_empty() {
                    message(
                        dlg,
                        "Choose at least one column.",
                        "Columns",
                        MB_OK | MB_ICONWARNING,
                    );
                    return None;
                }
                // Keep the current order, then add new columns in the standard order.
                let mut cols: Vec<Column> = self
                    .current
                    .iter()
                    .copied()
                    .filter(|c| on.contains(c))
                    .collect();
                cols.extend(on.into_iter().filter(|c| !self.current.contains(c)));
                self.result = Some(cols);
                Some(IDOK_ as isize)
            }
            _ => None,
        }
    }
}

/// Add/Remove Columns. Returns the new visible columns in display order.
pub fn columns(owner: HWND, current: &[Column]) -> Option<Vec<Column>> {
    let rows = Column::ALL.len().div_ceil(2) as i16;
    let mut t = Template::new("Add/Remove Columns", 220, 33 + rows * 13);
    for (i, c) in Column::ALL.iter().enumerate() {
        let x = if i % 2 == 0 { 7 } else { 110 };
        let y = 7 + (i / 2) as i16 * 13;
        t.item(
            "BUTTON",
            key_label(c.title()),
            COL_FIRST + i as u16,
            CHECKBOX,
            x,
            y,
            100,
            10,
        );
    }
    let by = 12 + rows * 13;
    t.button("Restore De&faults", COL_DEFAULTS, 7, by, 70)
        .button("OK", IDOK_, 109, by, 50)
        .button("Cancel", IDCANCEL_, 163, by, 50);
    let h = Rc::new(RefCell::new(ColumnsDlg {
        current: current.to_vec(),
        result: None,
    }));
    modal(owner, &t, h.clone());
    h.borrow_mut().result.take()
}

// ---------------------------------------------------------------------------------------------------------------
// Event Properties

const P_GENERAL: u16 = 100;
const P_FRIENDLY: u16 = 101;
const P_XML: u16 = 102;
const P_TEXT: u16 = 110;
const P_COPY: u16 = 120;
const P_PREV: u16 = 121;
const P_NEXT: u16 = 122;

/// What the Event Properties window asks the app for.
pub struct PropertiesSource {
    /// Text of the selected event in a mode (0 General, 1 Friendly, 2 XML).
    pub text: Box<dyn Fn(u8) -> String>,
    /// Moves the list selection by -1 or +1.
    pub step: Box<dyn Fn(i32)>,
    /// Whether there is an event above (-1) or below (+1) the selected one.
    pub can_step: Box<dyn Fn(i32) -> bool>,
    /// Copies the selected event (as XML if true).
    pub copy: Box<dyn Fn(bool)>,
}

struct PropertiesDlg {
    mode: u8,
    source: PropertiesSource,
}

impl PropertiesDlg {
    fn show(&self, dlg: HWND) {
        set_text(dlg, P_TEXT, &(self.source.text)(self.mode));
        self.enable_steps(dlg);
    }

    /// Greys Previous on the first event and Next on the last one.
    fn enable_steps(&self, dlg: HWND) {
        let steps = [(P_PREV, -1, P_NEXT), (P_NEXT, 1, P_PREV)];
        let can = steps.map(|(_, d, _)| (self.source.can_step)(d));
        for ((id, _, _), on) in steps.into_iter().zip(can) {
            if on {
                enable(dlg, id, true);
            }
        }
        for (i, (id, _, other)) in steps.into_iter().enumerate() {
            if !can[i] {
                // A greyed button must not keep the focus, or the keyboard stops working.
                if has_focus(dlg, id) {
                    focus(dlg, if can[1 - i] { other } else { IDOK_ });
                }
                enable(dlg, id, false);
            }
        }
    }
}

impl Handler for PropertiesDlg {
    fn init(&mut self, dlg: HWND) {
        set_label_column(item(dlg, P_TEXT));
        set_checked(dlg, P_GENERAL + self.mode as u16, true);
        self.show(dlg);
    }
    fn command(&mut self, dlg: HWND, id: u16, _code: u16) -> Option<isize> {
        match id {
            P_GENERAL | P_FRIENDLY | P_XML => {
                self.mode = (id - P_GENERAL) as u8;
                self.show(dlg);
            }
            P_PREV | P_NEXT => {
                (self.source.step)(if id == P_PREV { -1 } else { 1 });
                self.show(dlg);
            }
            P_COPY => (self.source.copy)(self.mode == 2),
            IDOK_ => return Some(IDOK_ as isize),
            _ => {}
        }
        None
    }
    fn refresh(&mut self, dlg: HWND) {
        self.show(dlg);
    }
}

/// The Event Properties window for the selected event. Returns the last view mode used.
pub fn properties(owner: HWND, mode: u8, source: PropertiesSource) -> u8 {
    let mut t = Template::new("Event Properties", 400, 290);
    t.item("BUTTON", "&General", P_GENERAL, RADIO_FIRST, 7, 7, 50, 10)
        .item(
            "BUTTON",
            "Details: &Friendly View",
            P_FRIENDLY,
            RADIO,
            62,
            7,
            95,
            10,
        )
        .item("BUTTON", "Details: &XML View", P_XML, RADIO, 160, 7, 85, 10)
        .item(
            "EDIT",
            "",
            P_TEXT,
            MULTILINE | ES_READONLY_,
            7,
            21,
            386,
            244,
        )
        .button("&Copy", P_COPY, 7, 270, 50)
        .button("&Previous", P_PREV, 61, 270, 50)
        .button("&Next", P_NEXT, 115, 270, 50)
        .button("Close", IDOK_, 343, 270, 50);
    let h = Rc::new(RefCell::new(PropertiesDlg { mode, source }));
    modal(owner, &t, h.clone());
    h.borrow().mode
}

const ES_READONLY_: u32 = windows::Win32::UI::WindowsAndMessaging::ES_READONLY as u32;

// ---------------------------------------------------------------------------------------------------------------
// Log Properties

const L_NAME: u16 = 100;
const L_PATH: u16 = 101;
const L_INFO: u16 = 102;
const L_ENABLED: u16 = 110;
const L_MAX: u16 = 111;
const L_OVERWRITE: u16 = 112;
const L_ARCHIVE: u16 = 113;
const L_KEEP: u16 = 114;
pub const L_CLEAR: u16 = 120;

pub enum LogPropsResult {
    Save {
        enabled: bool,
        max_size: u64,
        retention: Retention,
    },
    Clear,
}

struct LogPropsDlg {
    props: LogProperties,
    result: Option<LogPropsResult>,
}

pub fn size_text(bytes: u64) -> String {
    let groups = |n: u64| {
        let s = n.to_string();
        let mut out = String::new();
        for (i, c) in s.chars().enumerate() {
            if i > 0 && (s.len() - i).is_multiple_of(3) {
                out.push(',');
            }
            out.push(c);
        }
        out
    };
    let unit = if bytes >= 1 << 30 {
        format!("{:.2} GB", bytes as f64 / (1u64 << 30) as f64)
    } else if bytes >= 1 << 20 {
        format!("{:.2} MB", bytes as f64 / (1u64 << 20) as f64)
    } else {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    };
    format!("{unit} ({} bytes)", groups(bytes))
}

impl Handler for LogPropsDlg {
    fn init(&mut self, dlg: HWND) {
        let p = &self.props;
        set_text(dlg, L_NAME, &p.name);
        set_text(dlg, L_PATH, &p.file_path);
        set_label_column(item(dlg, L_INFO));
        let time = |t: Option<u64>| t.map(local_date_time).unwrap_or_else(|| "-".into());
        set_text(
            dlg,
            L_INFO,
            &format!(
                "Log type:\t{}\nLog size:\t{}\nEvents:\t{}\nCreated:\t{}\nModified:\t{}\nAccessed:\t{}",
                p.kind,
                p.size.map(size_text).unwrap_or_else(|| "-".into()),
                p.records
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "-".into()),
                time(p.created),
                time(p.modified),
                time(p.accessed),
            ),
        );
        set_checked(dlg, L_ENABLED, p.enabled);
        // Windows does not let the classic logs be turned off.
        enable(dlg, L_ENABLED, !p.classic);
        set_text(dlg, L_MAX, &(p.max_size / 1024).to_string());
        let r = match p.retention {
            Retention::Overwrite => L_OVERWRITE,
            Retention::Archive => L_ARCHIVE,
            Retention::DoNotOverwrite => L_KEEP,
        };
        set_checked(dlg, r, true);
    }
    fn command(&mut self, dlg: HWND, id: u16, _code: u16) -> Option<isize> {
        match id {
            L_CLEAR => {
                self.result = Some(LogPropsResult::Clear);
                Some(L_CLEAR as isize)
            }
            IDOK_ => {
                let Ok(kb) = get_text(dlg, L_MAX).trim().replace(',', "").parse::<u64>() else {
                    message(
                        dlg,
                        "Type the maximum log size in KB, as a whole number.",
                        "Log Properties",
                        MB_OK | MB_ICONWARNING,
                    );
                    return None;
                };
                // The Event Log service needs at least 1 MB and a multiple of 64 KB.
                let kb = (kb.max(1028) / 64) * 64;
                let retention = if checked(dlg, L_ARCHIVE) {
                    Retention::Archive
                } else if checked(dlg, L_KEEP) {
                    Retention::DoNotOverwrite
                } else {
                    Retention::Overwrite
                };
                self.result = Some(LogPropsResult::Save {
                    enabled: checked(dlg, L_ENABLED),
                    max_size: kb * 1024,
                    retention,
                });
                Some(IDOK_ as isize)
            }
            _ => None,
        }
    }
}

/// Log Properties for one log. Returns what the user chose to do.
pub fn log_properties(owner: HWND, props: LogProperties) -> Option<LogPropsResult> {
    let mut t = Template::new("Log Properties", 320, 222);
    t.label("Full &Name:", 7, 9, 50, 10)
        .item("EDIT", "", L_NAME, EDIT_READONLY, 60, 7, 253, 13)
        .label("Log &path:", 7, 25, 50, 10)
        .item("EDIT", "", L_PATH, EDIT_READONLY, 60, 23, 253, 13)
        .item("EDIT", "", L_INFO, TEXT, 7, 42, 306, 60)
        .item(
            "BUTTON",
            "&Enable logging",
            L_ENABLED,
            CHECKBOX,
            7,
            108,
            150,
            10,
        )
        .label("&Maximum log size (KB):", 7, 126, 90, 10)
        .item("EDIT", "", L_MAX, EDIT, 100, 124, 70, 13)
        .label("When maximum event log size is reached:", 7, 144, 200, 10)
        .item(
            "BUTTON",
            "&Overwrite events as needed (oldest events first)",
            L_OVERWRITE,
            RADIO_FIRST,
            14,
            157,
            290,
            10,
        )
        .item(
            "BUTTON",
            "&Archive the log when full, do not overwrite events",
            L_ARCHIVE,
            RADIO,
            14,
            169,
            290,
            10,
        )
        .item(
            "BUTTON",
            "&Do not overwrite events (Clear logs manually)",
            L_KEEP,
            RADIO,
            14,
            181,
            290,
            10,
        )
        .button("C&lear Log", L_CLEAR, 7, 201, 60)
        .button("OK", IDOK_, 209, 201, 50)
        .button("Cancel", IDCANCEL_, 263, 201, 50);
    let h = Rc::new(RefCell::new(LogPropsDlg {
        props,
        result: None,
    }));
    modal(owner, &t, h.clone());
    h.borrow_mut().result.take()
}

// ---------------------------------------------------------------------------------------------------------------
// Tiny helpers for message boxes elsewhere.

pub fn warn(owner: HWND, text: &str, title: &str) {
    message(owner, text, title, MB_OK | MB_ICONWARNING);
}
