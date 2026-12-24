//! Filter Current Log: the fields of the built-in Filter dialog, evaluated in memory against the index, and turned
//! into the same XPath query the built-in viewer generates (for the XML view, saving filtered events and custom
//! views).

use crate::index::{Entry, Index};
use crate::model::{FILTER_LEVELS, Level, filetime_to_utc};
use std::collections::{HashMap, HashSet};

/// The "Logged" choice.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Logged {
    #[default]
    AnyTime,
    /// The last N hours (1, 12, 24, 168 = 7 days, 720 = 30 days).
    LastHours(u32),
    /// From and to, as FILETIMEs (UTC). Either end may be open.
    Range { from: Option<u64>, to: Option<u64> },
}

pub const LOGGED_CHOICES: &[(&str, u32)] = &[
    ("Last hour", 1),
    ("Last 12 hours", 12),
    ("Last 24 hours", 24),
    ("Last 7 days", 168),
    ("Last 30 days", 720),
];

/// Standard keyword bits and their names, as the built-in Keywords box lists them.
pub const STANDARD_KEYWORDS: &[(&str, u64)] = &[
    ("Audit Failure", 0x0010_0000_0000_0000),
    ("Audit Success", 0x0020_0000_0000_0000),
    ("Classic", 0x0080_0000_0000_0000),
    ("Correlation Hint", 0x0040_0000_0000_0000),
    ("Response Time", 0x0001_0000_0000_0000),
    ("SQM", 0x0008_0000_0000_0000),
    ("WDI Context", 0x0002_0000_0000_0000),
    ("WDI Diag", 0x0004_0000_0000_0000),
];

/// The fields of the Filter dialog. Empty means "any".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub logged: Logged,
    pub levels: Vec<Level>,
    /// The Event IDs box as typed: `1,3,5-99,-76` (a leading minus excludes).
    pub event_ids: String,
    pub sources: Vec<String>,
    /// Task category names or numbers.
    pub tasks: Vec<String>,
    /// Keyword names (see `STANDARD_KEYWORDS`) or hex masks (`0x8000000000000000`).
    pub keywords: Vec<String>,
    /// `DOMAIN\name` or SID strings.
    pub users: Vec<String>,
    pub computers: Vec<String>,
}

/// Parsed Event IDs box.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IdSpec {
    pub include: Vec<(u32, u32)>,
    pub exclude: Vec<(u32, u32)>,
}

impl IdSpec {
    pub fn parse(text: &str) -> Result<IdSpec, String> {
        let mut spec = IdSpec::default();
        let text = text.trim();
        if text.is_empty() || text.eq_ignore_ascii_case("<All Event IDs>") {
            return Ok(spec);
        }
        for part in text.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let (exclude, body) = match part.strip_prefix('-') {
                Some(rest) => (true, rest.trim()),
                None => (false, part),
            };
            let num = |s: &str| {
                s.trim().parse::<u32>().map_err(|_| {
                    format!("\"{part}\" is not an event ID or range. Use numbers and ranges, like 1,3,5-99,-76.")
                })
            };
            let range = match body.split_once('-') {
                Some((a, b)) => (num(a)?, num(b)?),
                None => {
                    let n = num(body)?;
                    (n, n)
                }
            };
            if range.0 > range.1 {
                return Err(format!(
                    "The range \"{part}\" goes backwards. Write the lower number first."
                ));
            }
            if exclude {
                spec.exclude.push(range)
            } else {
                spec.include.push(range)
            }
        }
        Ok(spec)
    }

    pub fn matches(&self, id: u32) -> bool {
        let inside = |r: &[(u32, u32)]| r.iter().any(|&(a, b)| (a..=b).contains(&id));
        (self.include.is_empty() || inside(&self.include)) && !inside(&self.exclude)
    }
}

/// Parses a keywords entry: a standard name or a hex mask.
pub fn keyword_mask(name: &str) -> Result<u64, String> {
    let n = name.trim();
    if let Some((_, bits)) = STANDARD_KEYWORDS
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(n))
    {
        return Ok(*bits);
    }
    let hex = n
        .strip_prefix("0x")
        .or_else(|| n.strip_prefix("0X"))
        .unwrap_or(n);
    u64::from_str_radix(hex, 16).map_err(|_| {
        format!("\"{n}\" is not a keyword. Use a name like Audit Success or a hex mask like 0x8000000000000000.")
    })
}

/// FILETIME ticks per hour.
const HOUR: u64 = 36_000_000_000;

/// Splits a comma or semicolon separated box into trimmed, non-empty items.
pub fn split_list(text: &str) -> Vec<String> {
    text.split([',', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

/// What a query needs for the names typed in the boxes: the SID of each account name, and the (provider, task
/// number) pairs each task category name stands for. Keys are lowercase.
#[derive(Clone, Debug, Default)]
pub struct Names {
    pub users: HashMap<String, String>,
    pub tasks: HashMap<String, Vec<(String, u16)>>,
}

impl Names {
    fn sid(&self, name: &str) -> Option<&str> {
        self.users.get(&name.to_lowercase()).map(String::as_str)
    }

    fn tasks(&self, name: &str) -> &[(String, u16)] {
        self.tasks
            .get(&name.to_lowercase())
            .map_or(&[], Vec::as_slice)
    }
}

/// Names that a filter matches against but the index doesn't store: task category and account names.
/// The engine fills these in (from the formatter) before evaluating a filter that uses them.
#[derive(Clone, Debug, Default)]
pub struct Labels {
    /// (provider id, task) -> task category name.
    pub tasks: HashMap<(u32, u16), String>,
    /// user SID id -> account name.
    pub users: HashMap<u32, String>,
}

impl Filter {
    pub fn is_empty(&self) -> bool {
        *self == Filter::default()
    }

    /// Checks the boxes the user typed into. Returns the first problem in words.
    pub fn validate(&self) -> Result<(), String> {
        IdSpec::parse(&self.event_ids)?;
        for k in &self.keywords {
            keyword_mask(k)?;
        }
        if let Logged::Range {
            from: Some(a),
            to: Some(b),
        } = self.logged
            && a > b
        {
            return Err("The \"From\" time is after the \"To\" time.".into());
        }
        Ok(())
    }

    pub fn needs_task_names(&self) -> bool {
        self.tasks.iter().any(|t| t.parse::<u16>().is_err())
    }

    pub fn needs_user_names(&self) -> bool {
        self.users.iter().any(|u| !is_sid(u))
    }

    /// The account and task category names that `names` can't turn into a SID or task numbers. A query keeps
    /// them as conditions no event meets, which is what the in-memory filter does with them too.
    pub fn unresolved(&self, names: &Names) -> Vec<String> {
        let users = self
            .users
            .iter()
            .filter(|u| !is_sid(u) && names.sid(u).is_none());
        let tasks = self
            .tasks
            .iter()
            .filter(|t| t.parse::<u16>().is_err() && names.tasks(t).is_empty());
        users.chain(tasks).cloned().collect()
    }

    /// Prepares the filter for fast evaluation against one index. `now` is the current FILETIME.
    pub fn compile(&self, index: &Index, labels: &Labels, now: u64) -> Result<Compiled, String> {
        self.validate()?;
        let ids = IdSpec::parse(&self.event_ids)?;
        let set_of = |wanted: &[String]| -> Option<HashSet<u32>> {
            if wanted.is_empty() {
                return None;
            }
            Some(
                index
                    .strings
                    .ids_where(|s| wanted.iter().any(|w| w.eq_ignore_ascii_case(s)))
                    .into_iter()
                    .collect(),
            )
        };
        let users = if self.users.is_empty() {
            None
        } else {
            let mut set: HashSet<u32> = set_of(&self.users).unwrap_or_default();
            for (&id, name) in &labels.users {
                if self.users.iter().any(|u| u.eq_ignore_ascii_case(name)) {
                    set.insert(id);
                }
            }
            Some(set)
        };
        let tasks = if self.tasks.is_empty() {
            None
        } else {
            let numbers: HashSet<u16> = self.tasks.iter().filter_map(|t| t.parse().ok()).collect();
            let names: HashSet<(u32, u16)> = labels
                .tasks
                .iter()
                .filter(|(_, n)| self.tasks.iter().any(|t| t.eq_ignore_ascii_case(n)))
                .map(|(k, _)| *k)
                .collect();
            Some((numbers, names))
        };
        let keywords = if self.keywords.is_empty() {
            0
        } else {
            self.keywords
                .iter()
                .map(|k| keyword_mask(k))
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .fold(0, |a, b| a | b)
        };
        let (from, to) = match self.logged {
            Logged::AnyTime => (None, None),
            Logged::LastHours(h) => (Some(now.saturating_sub(h as u64 * HOUR)), None),
            Logged::Range { from, to } => (from, to),
        };
        let levels: Vec<u8> = self
            .levels
            .iter()
            .flat_map(|l| match l {
                // Information also covers LogAlways (level 0), which is what audit events have.
                Level::Information => vec![
                    Level::Information,
                    Level::LogAlways,
                    Level::AuditSuccess,
                    Level::AuditFailure,
                ],
                l => vec![*l],
            })
            .map(Level::to_byte)
            .collect();
        Ok(Compiled {
            levels,
            ids,
            sources: set_of(&self.sources),
            computers: set_of(&self.computers),
            users,
            tasks,
            keywords,
            from,
            to,
        })
    }

    /// The XPath that selects the events this filter keeps (exclusions are in `suppress_xpath`).
    /// `names` gives the SIDs and task numbers of the names typed in the boxes (see `unresolved`).
    pub fn select_xpath(&self, names: &Names) -> String {
        let mut parts: Vec<String> = Vec::new();
        if !self.sources.is_empty() {
            let names: Vec<String> = self
                .sources
                .iter()
                .map(|s| format!("@Name='{}'", xpath_str(s)))
                .collect();
            parts.push(format!("Provider[{}]", names.join(" or ")));
        }
        if !self.levels.is_empty() {
            let mut lv: Vec<String> = Vec::new();
            for (level, _) in FILTER_LEVELS {
                if !self.levels.contains(level) {
                    continue;
                }
                match level {
                    Level::Critical => lv.push("Level=1".into()),
                    Level::Error => lv.push("Level=2".into()),
                    Level::Warning => lv.push("Level=3".into()),
                    Level::Information => {
                        lv.push("Level=4".into());
                        lv.push("Level=0".into());
                    }
                    Level::Verbose => lv.push("Level=5".into()),
                    _ => {}
                }
            }
            parts.push(format!("({})", lv.join(" or ")));
        }
        if let Ok(ids) = IdSpec::parse(&self.event_ids)
            && !ids.include.is_empty()
        {
            parts.push(format!("({})", id_terms(&ids.include)));
        }
        let mut tasks: Vec<String> = Vec::new();
        for t in &self.tasks {
            let terms = match t.parse::<u16>() {
                Ok(n) => vec![format!("Task={n}")],
                // A task number belongs to its provider, so a name stands for provider and number together.
                Err(_) => names
                    .tasks(t)
                    .iter()
                    .map(|(p, n)| format!("(Provider[@Name='{}'] and Task={n})", xpath_str(p)))
                    .collect(),
            };
            for term in if terms.is_empty() {
                // No task is numbered above 65535.
                vec!["Task=65536".to_string()]
            } else {
                terms
            } {
                if !tasks.contains(&term) {
                    tasks.push(term);
                }
            }
        }
        if !tasks.is_empty() {
            parts.push(format!("({})", tasks.join(" or ")));
        }
        let mask = self
            .keywords
            .iter()
            .filter_map(|k| keyword_mask(k).ok())
            .fold(0u64, |a, b| a | b);
        if mask != 0 {
            parts.push(format!("band(Keywords,{mask})"));
        }
        match self.logged {
            Logged::AnyTime => {}
            Logged::LastHours(h) => parts.push(format!(
                "TimeCreated[timediff(@SystemTime) <= {}]",
                h as u64 * 3_600_000
            )),
            Logged::Range { from, to } => {
                let mut t = Vec::new();
                if let Some(f) = from {
                    t.push(format!("@SystemTime>='{}'", iso_time(f)));
                }
                if let Some(x) = to {
                    t.push(format!("@SystemTime<='{}'", iso_time(x)));
                }
                if !t.is_empty() {
                    parts.push(format!("TimeCreated[{}]", t.join(" and ")));
                }
            }
        }
        if !self.computers.is_empty() {
            let c: Vec<String> = self
                .computers
                .iter()
                .map(|c| format!("Computer='{}'", xpath_str(c)))
                .collect();
            parts.push(format!("({})", c.join(" or ")));
        }
        let sids: Vec<String> = self
            .users
            .iter()
            // An account Windows doesn't know keeps its name, which matches no SID.
            .map(|u| names.sid(u).unwrap_or(u.as_str()))
            .map(|s| format!("@UserID='{}'", xpath_str(s)))
            .collect();
        if !sids.is_empty() {
            parts.push(format!("Security[{}]", sids.join(" or ")));
        }
        if parts.is_empty() {
            "*".into()
        } else {
            format!("*[System[{}]]", parts.join(" and "))
        }
    }

    /// The XPath for excluded event IDs (`-76`), if any.
    pub fn suppress_xpath(&self) -> Option<String> {
        let ids = IdSpec::parse(&self.event_ids).ok()?;
        (!ids.exclude.is_empty()).then(|| format!("*[System[({})]]", id_terms(&ids.exclude)))
    }

    /// The whole query as `<QueryList>` XML for the given logs (channel names or `file://` paths).
    pub fn query_list(&self, paths: &[String], names: &Names) -> String {
        query_list(
            paths,
            &self.select_xpath(names),
            self.suppress_xpath().as_deref(),
        )
    }
}

/// Splits at `sep` outside brackets, parentheses and quotes.
fn split_top<'a>(s: &'a str, sep: &str) -> Vec<&'a str> {
    let (mut out, mut start, mut depth, mut quoted) = (Vec::new(), 0, 0i32, false);
    for (i, c) in s.char_indices() {
        match c {
            '\'' => quoted = !quoted,
            '[' | '(' if !quoted => depth += 1,
            ']' | ')' if !quoted => depth -= 1,
            _ => {}
        }
        if depth == 0 && !quoted && i >= start && s[i..].starts_with(sep) {
            out.push(s[start..i].trim());
            start = i + sep.len();
        }
    }
    out.push(s[start..].trim());
    out
}

/// Query XML with the whitespace that means nothing taken out, for comparing.
fn squeeze(xml: &str) -> String {
    let words: Vec<&str> = xml.split_whitespace().collect();
    words.join(" ").replace("> <", "><")
}

/// The quoted value in `name='value'`. `None` if the filter boxes, which are comma separated, can't hold it.
fn quoted(term: &str, name: &str) -> Option<String> {
    let v = term
        .strip_prefix(name)?
        .strip_prefix("='")?
        .strip_suffix('\'')?;
    (!v.contains([',', ';', '\''])).then(|| v.to_string())
}

/// `EventID=7` or `(EventID >= 5 and EventID <= 9)` as typed in the Event IDs box.
fn id_text(term: &str) -> Option<String> {
    if let Some(n) = term.strip_prefix("EventID=") {
        return n.parse::<u32>().ok().map(|n| n.to_string());
    }
    let (a, b) = term
        .strip_prefix("(EventID >= ")?
        .strip_suffix(')')?
        .split_once(" and EventID <= ")?;
    Some(format!(
        "{}-{}",
        a.parse::<u32>().ok()?,
        b.parse::<u32>().ok()?
    ))
}

fn system_terms(xpath: &str) -> Option<&str> {
    xpath.strip_prefix("*[System[")?.strip_suffix("]]")
}

/// The FILETIME `iso_time` wrote.
fn parse_iso(s: &str) -> Option<u64> {
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<u32>().ok();
    let t = utc_to_filetime(
        n(0..4)? as i64,
        n(5..7)?,
        n(8..10)?,
        n(11..13)?,
        n(14..16)?,
        n(17..19)?,
    );
    let ms = s.get(20..).and_then(|f| f.strip_suffix('Z')).unwrap_or("0");
    Some(t + ms.get(..3).unwrap_or("0").parse::<u64>().ok()? * 10_000)
}

impl Filter {
    /// The filter whose `query_list` is `xml`, so a saved view opens in the same boxes it was made with.
    /// `None` for a query the boxes can't show in full; that one has to be edited as XML.
    pub fn from_query_list(xml: &str, paths: &[String]) -> Option<Filter> {
        let root = crate::eventxml::parse(xml)?;
        let query = root.child("Query")?;
        let text = |name: &str| query.child(name).map(|n| n.text.trim().to_string());
        let mut f = Filter::default();
        let mut ids: Vec<String> = Vec::new();
        let select = text("Select")?;
        if select != "*" {
            for part in split_top(system_terms(&select)?, " and ") {
                f.read_term(part, &mut ids)?;
            }
        }
        if let Some(s) = text("Suppress") {
            let terms = system_terms(&s)?.strip_prefix('(')?.strip_suffix(')')?;
            for t in split_top(terms, " or ") {
                ids.push(format!("-{}", id_text(t)?));
            }
        }
        f.event_ids = ids.join(",");
        // The proof that nothing was missed: the boxes give the same query back.
        (squeeze(&f.query_list(paths, &Names::default())) == squeeze(xml)).then_some(f)
    }

    fn read_term(&mut self, part: &str, ids: &mut Vec<String>) -> Option<()> {
        let inside = |open: &str, close: char| part.strip_prefix(open)?.strip_suffix(close);
        if let Some(names) = inside("Provider[", ']') {
            for t in split_top(names, " or ") {
                self.sources.push(quoted(t, "@Name")?);
            }
        } else if let Some(mask) = inside("band(Keywords,", ')') {
            let mut mask: u64 = mask.parse().ok()?;
            for (name, bit) in STANDARD_KEYWORDS {
                if mask & bit != 0 {
                    self.keywords.push(name.to_string());
                    mask &= !bit;
                }
            }
            if mask != 0 {
                self.keywords.push(format!("{mask:#x}"));
            }
        } else if let Some(t) = inside("TimeCreated[", ']') {
            if let Some(ms) = t.strip_prefix("timediff(@SystemTime) <= ") {
                let hours = u32::try_from(ms.parse::<u64>().ok()? / 3_600_000).ok()?;
                // Only the choices the Logged box offers.
                LOGGED_CHOICES.iter().find(|(_, h)| *h == hours)?;
                self.logged = Logged::LastHours(hours);
            } else {
                let (a, b) = t.split_once(" and ")?;
                self.logged = Logged::Range {
                    from: Some(parse_iso(&quoted(a, "@SystemTime>")?)?),
                    to: Some(parse_iso(&quoted(b, "@SystemTime<")?)?),
                };
            }
        } else if let Some(sids) = inside("Security[", ']') {
            for t in split_top(sids, " or ") {
                self.users.push(quoted(t, "@UserID")?);
            }
        } else {
            for t in split_top(inside("(", ')')?, " or ") {
                if let Some(n) = t.strip_prefix("Level=") {
                    self.levels.push(match n {
                        "1" => Level::Critical,
                        "2" => Level::Error,
                        "3" => Level::Warning,
                        "4" => Level::Information,
                        "5" => Level::Verbose,
                        "0" => continue, // comes with Information
                        _ => return None,
                    });
                } else if let Some(n) = t.strip_prefix("Task=") {
                    self.tasks.push(n.parse::<u16>().ok()?.to_string());
                } else if t.starts_with("Computer=") {
                    self.computers.push(quoted(t, "Computer")?);
                } else {
                    ids.push(id_text(t)?);
                }
            }
        }
        Some(())
    }
}

/// Builds `<QueryList>` XML with one Select (and optionally one Suppress) per log.
pub fn query_list(paths: &[String], select: &str, suppress: Option<&str>) -> String {
    let first = paths.first().map(String::as_str).unwrap_or("");
    let mut x = format!(
        "<QueryList>\r\n  <Query Id=\"0\" Path=\"{}\">\r\n",
        xml_escape(first)
    );
    for p in paths {
        x.push_str(&format!(
            "    <Select Path=\"{}\">{}</Select>\r\n",
            xml_escape(p),
            xml_escape(select)
        ));
        if let Some(s) = suppress {
            x.push_str(&format!(
                "    <Suppress Path=\"{}\">{}</Suppress>\r\n",
                xml_escape(p),
                xml_escape(s)
            ));
        }
    }
    x.push_str("  </Query>\r\n</QueryList>");
    x
}

fn id_terms(ranges: &[(u32, u32)]) -> String {
    ranges
        .iter()
        .map(|&(a, b)| {
            if a == b {
                format!("EventID={a}")
            } else {
                format!("(EventID >= {a} and EventID <= {b})")
            }
        })
        .collect::<Vec<_>>()
        .join(" or ")
}

pub fn is_sid(s: &str) -> bool {
    s.len() > 4 && s[..4].eq_ignore_ascii_case("S-1-")
}

/// Escapes a value for a single-quoted XPath string. XPath 1.0 has no escape for `'`, so it is dropped.
fn xpath_str(s: &str) -> String {
    s.replace('\'', "")
}

pub fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// `2026-12-11T13:14:15.000Z` for a FILETIME.
pub fn iso_time(ft: u64) -> String {
    let (y, mo, d, h, mi, s) = filetime_to_utc(ft);
    let ms = (ft / 10_000) % 1000;
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{ms:03}Z")
}

/// FILETIME for a UTC civil time.
pub fn utc_to_filetime(y: i64, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> u64 {
    // Days-from-civil (Howard Hinnant's algorithm).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mo as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + h as i64 * 3600 + mi as i64 * 60 + s as i64;
    ((secs + 11_644_473_600).max(0) as u64) * 10_000_000
}

/// Task numbers, and (provider id, task) pairs whose name matched.
type TaskSet = (HashSet<u16>, HashSet<(u32, u16)>);

/// A filter ready to test entries of one index.
#[derive(Debug)]
pub struct Compiled {
    levels: Vec<u8>,
    ids: IdSpec,
    sources: Option<HashSet<u32>>,
    computers: Option<HashSet<u32>>,
    users: Option<HashSet<u32>>,
    tasks: Option<TaskSet>,
    keywords: u64,
    from: Option<u64>,
    to: Option<u64>,
}

impl Compiled {
    pub fn matches(&self, e: &Entry) -> bool {
        if !self.levels.is_empty() && !self.levels.contains(&e.level) {
            return false;
        }
        if !self.ids.matches(e.event_id) {
            return false;
        }
        if self.from.is_some_and(|f| e.time < f) || self.to.is_some_and(|t| e.time > t) {
            return false;
        }
        if self
            .sources
            .as_ref()
            .is_some_and(|s| !s.contains(&e.provider))
        {
            return false;
        }
        if self
            .computers
            .as_ref()
            .is_some_and(|s| !s.contains(&e.computer))
        {
            return false;
        }
        if self.users.as_ref().is_some_and(|s| !s.contains(&e.user)) {
            return false;
        }
        if let Some((numbers, names)) = &self.tasks
            && !numbers.contains(&e.task)
            && !names.contains(&(e.provider, e.task))
        {
            return false;
        }
        self.keywords == 0 || e.keywords & self.keywords != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::fake_row;

    #[test]
    fn names_become_sids_and_task_numbers() {
        let f = Filter {
            users: vec!["NT AUTHORITY\\SYSTEM".into(), "nobody".into()],
            tasks: vec!["Logon".into(), "3".into(), "Unknown".into()],
            ..Default::default()
        };
        let names = Names {
            users: HashMap::from([("nt authority\\system".into(), "S-1-5-18".into())]),
            tasks: HashMap::from([(
                "logon".into(),
                vec![("Microsoft-Windows-Security-Auditing".into(), 12544)],
            )]),
        };
        assert_eq!(
            f.select_xpath(&names),
            "*[System[((Provider[@Name='Microsoft-Windows-Security-Auditing'] and Task=12544) or Task=3 or \
             Task=65536) and Security[@UserID='S-1-5-18' or @UserID='nobody']]]"
        );
        assert_eq!(f.unresolved(&names), vec!["nobody", "Unknown"]);
        assert!(Filter::default().unresolved(&Names::default()).is_empty());
    }

    #[test]
    fn filters_come_back_from_their_query() {
        let paths = ["Application".to_string(), "A & B/Admin".to_string()];
        let t = utc_to_filetime(2026, 12, 21, 10, 30, 5);
        let full = Filter {
            logged: Logged::Range {
                from: Some(t),
                to: Some(t + 36_000_000_000),
            },
            levels: vec![Level::Error, Level::Information],
            event_ids: "1,5-99,-76,-80-82".into(),
            sources: vec!["Service Control Manager".into(), "R&D".into()],
            tasks: vec!["7".into()],
            keywords: vec!["Audit Success".into(), "0x8000000000000000".into()],
            users: vec!["S-1-5-18".into()],
            computers: vec!["pc and or (1)".into()],
        };
        let day = Filter {
            logged: Logged::LastHours(24),
            ..Default::default()
        };
        let excluded = Filter {
            event_ids: "-4".into(),
            ..Default::default()
        };
        for f in [full, day, excluded, Filter::default()] {
            let xml = f.query_list(&paths, &Names::default());
            assert_eq!(
                Filter::from_query_list(&xml, &paths).as_ref(),
                Some(&f),
                "{xml}"
            );
        }
    }

    #[test]
    fn queries_the_boxes_cannot_show_stay_xml() {
        let paths = ["Application".to_string()];
        for q in [
            "*[System[(Level=2)]] and *[EventData[Data='x']]",
            "*[System[(Level=9)]]",
            "*[System[(EventID=1) or (EventID=2)]]",
            "*[System[TimeCreated[timediff(@SystemTime) <= 7200000]]]",
            "*[System[TimeCreated[@SystemTime>='2026-12-21T10:30:05.000Z']]]",
            "*[System[Provider[@Name='a,b']]]",
            "*[System[(",
            "",
        ] {
            let xml = query_list(&paths, q, None);
            assert_eq!(Filter::from_query_list(&xml, &paths), None, "{q}");
        }
        assert_eq!(Filter::from_query_list("nonsense", &paths), None);
    }

    #[test]
    fn event_ids_parse_like_builtin_dialog() {
        let s = IdSpec::parse("1, 3,5-99,-76").unwrap();
        assert_eq!(s.include, [(1, 1), (3, 3), (5, 99)]);
        assert_eq!(s.exclude, [(76, 76)]);
        assert!(s.matches(1) && s.matches(50) && !s.matches(76) && !s.matches(2));
        assert!(IdSpec::parse("<All Event IDs>").unwrap().matches(7));
        assert!(IdSpec::parse("abc").is_err());
        assert!(IdSpec::parse("9-3").is_err());
        assert!(IdSpec::parse("-5").unwrap().matches(4));
    }

    #[test]
    fn xpath_matches_builtin_shape() {
        let f = Filter {
            levels: vec![Level::Error, Level::Critical],
            event_ids: "4624,1000-1002,-4634".into(),
            sources: vec!["Service Control Manager".into()],
            logged: Logged::LastHours(24),
            ..Default::default()
        };
        assert_eq!(
            f.select_xpath(&Names::default()),
            "*[System[Provider[@Name='Service Control Manager'] and (Level=1 or Level=2) and \
             (EventID=4624 or (EventID >= 1000 and EventID <= 1002)) and \
             TimeCreated[timediff(@SystemTime) <= 86400000]]]"
        );
        assert_eq!(f.suppress_xpath().unwrap(), "*[System[(EventID=4634)]]");
        let q = f.query_list(&["System".into()], &Names::default());
        assert!(q.contains("<Select Path=\"System\">*[System[Provider[@Name='Service Control Manager'] and (Level=1 or Level=2) and (EventID=4624 or (EventID &gt;= 1000"));
        assert!(q.contains("<Suppress Path=\"System\">"));
        assert_eq!(Filter::default().select_xpath(&Names::default()), "*");
    }

    #[test]
    fn information_includes_level_zero() {
        let f = Filter {
            levels: vec![Level::Information],
            ..Default::default()
        };
        assert_eq!(
            f.select_xpath(&Names::default()),
            "*[System[(Level=4 or Level=0)]]"
        );
    }

    #[test]
    fn in_memory_filter_matches_xpath_meaning() {
        let mut ix = Index::default();
        let rows: Vec<_> = (0..1000).map(fake_row).collect();
        ix.push(&rows);
        let f = Filter {
            levels: vec![Level::Error],
            sources: vec!["provider3".into()],
            event_ids: "1-500,-17".into(),
            ..Default::default()
        };
        let c = f.compile(&ix, &Labels::default(), 0).unwrap();
        let got: Vec<usize> = (0..ix.len())
            .filter(|&i| c.matches(&ix.entries[i]))
            .collect();
        let want: Vec<usize> = (0..1000)
            .filter(|&i| {
                let r = &rows[i];
                r.level == Level::Error
                    && r.provider == "Provider3"
                    && (1..=500).contains(&r.event_id)
                    && r.event_id != 17
            })
            .collect();
        assert!(!want.is_empty());
        assert_eq!(got, want);
    }

    #[test]
    fn time_filters() {
        let mut ix = Index::default();
        let rows: Vec<_> = (0..100).map(fake_row).collect();
        ix.push(&rows);
        let now = fake_row(0).time_created;
        // fake rows are 1 s apart, newest first: the last minute is rows 0..=60.
        let f = Filter {
            logged: Logged::Range {
                from: Some(now - 60 * 10_000_000),
                to: None,
            },
            ..Default::default()
        };
        let c = f.compile(&ix, &Labels::default(), now).unwrap();
        assert_eq!(ix.entries.iter().filter(|e| c.matches(e)).count(), 61);
        let f = Filter {
            logged: Logged::LastHours(1),
            ..Default::default()
        };
        let c = f.compile(&ix, &Labels::default(), now).unwrap();
        assert_eq!(ix.entries.iter().filter(|e| c.matches(e)).count(), 100);
    }

    #[test]
    fn users_match_by_sid_or_name() {
        let mut ix = Index::default();
        let rows: Vec<_> = (0..20).map(fake_row).collect();
        ix.push(&rows);
        let sid = ix.strings.ids_where(|s| s == "S-1-5-18")[0];
        let labels = Labels {
            users: HashMap::from([(sid, "NT AUTHORITY\\SYSTEM".to_string())]),
            ..Default::default()
        };
        for who in ["S-1-5-18", "nt authority\\system"] {
            let f = Filter {
                users: vec![who.into()],
                ..Default::default()
            };
            let c = f.compile(&ix, &labels, 0).unwrap();
            assert_eq!(ix.entries.iter().filter(|e| c.matches(e)).count(), 4);
        }
    }

    #[test]
    fn keywords_and_times_format() {
        assert_eq!(
            keyword_mask("audit success").unwrap(),
            0x0020_0000_0000_0000
        );
        assert_eq!(keyword_mask("0x10").unwrap(), 16);
        assert!(keyword_mask("nope").is_err());
        let ft = utc_to_filetime(2024, 2, 29, 12, 34, 56);
        assert_eq!(filetime_to_utc(ft), (2024, 2, 29, 12, 34, 56));
        assert_eq!(iso_time(ft), "2024-02-29T12:34:56.000Z");
    }
}
