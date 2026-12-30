//! Custom views, stored in the built-in Event Viewer's own file format (`<ViewerConfig>`), so a view exported from
//! one viewer imports into the other.

use crate::eventxml::{parse, unescape};
use crate::filter::{query_list, xml_escape};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomView {
    pub name: String,
    pub description: String,
    /// The `<QueryList>` XML.
    pub query: String,
}

impl CustomView {
    /// Reads a view file. Returns `None` if it isn't a `<ViewerConfig>` with a query.
    pub fn parse(text: &str) -> Option<CustomView> {
        let start = text.find("<QueryList")?;
        let end = text[start..].find("</QueryList>")? + start + "</QueryList>".len();
        let query = text[start..end].to_string();
        let root = parse(text)?;
        let node = root.child("QueryConfig")?.child("QueryNode")?;
        Some(CustomView {
            name: node
                .child("Name")
                .map(|n| n.text.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "Custom View".into()),
            description: node
                .child("Description")
                .map(|n| n.text.clone())
                .unwrap_or_default(),
            query,
        })
    }

    /// The view as a `<ViewerConfig>` file.
    pub fn to_xml(&self) -> String {
        format!(
            "<ViewerConfig>\r\n  <QueryConfig>\r\n    <QueryParams>\r\n      <UserQuery />\r\n    </QueryParams>\r\n    \
             <QueryNode>\r\n      <Name>{}</Name>\r\n      <Description>{}</Description>\r\n      {}\r\n    \
             </QueryNode>\r\n  </QueryConfig>\r\n</ViewerConfig>\r\n",
            xml_escape(&self.name),
            xml_escape(&self.description),
            self.query.trim()
        )
    }

    /// The logs the view reads (the `Path` of each `Select`).
    pub fn paths(&self) -> Vec<String> {
        query_paths(&self.query)
    }
}

/// The logs a `<QueryList>` reads (the `Path` of each `Select`).
pub fn query_paths(query: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = query;
    while let Some(i) = rest.find("<Select") {
        rest = &rest[i..];
        let Some(gt) = rest.find('>') else { break };
        let tag = &rest[..gt];
        if let Some(p) = tag.find("Path=") {
            let v = &tag[p + 5..];
            if let Some(q) = v.chars().next()
                && let Some(end) = v[1..].find(q)
            {
                let path = unescape(&v[1..1 + end]);
                if !out.contains(&path) {
                    out.push(path);
                }
            }
        }
        rest = &rest[gt..];
    }
    out
}

/// The built-in "Administrative Events" view: Critical, Error and Warning events from every Admin log.
pub fn administrative_events(admin_logs: &[String]) -> CustomView {
    CustomView {
        name: "Administrative Events".into(),
        description: "Critical, Error and Warning events from all administrative logs.".into(),
        query: query_list(
            admin_logs,
            "*[System[(Level=1 or Level=2 or Level=3)]]",
            None,
        ),
    }
}

/// A file name for a new view, like the built-in `View_0.xml`, that isn't in `taken`.
pub fn new_file_name(taken: &[String]) -> String {
    (0..)
        .map(|i| format!("View_{i}.xml"))
        .find(|n| !taken.iter().any(|t| t.eq_ignore_ascii_case(n)))
        .expect("a free name")
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUILTIN: &str = r#"<ViewerConfig><QueryConfig><QueryParams><UserQuery /></QueryParams><QueryNode><Name>Errors &amp; warnings</Name><Description>Mine</Description><QueryList><Query Id="0" Path="Application"><Select Path="Application">*[System[(Level=2 or Level=3)]]</Select><Select Path="System">*[System[(Level=2 or Level=3)]]</Select></Query></QueryList></QueryNode></QueryConfig><ResultsConfig><Columns><Column Name="Level" Type="System.String" Path="Event/System/Level" Visible="">150</Column></Columns></ResultsConfig></ViewerConfig>"#;

    #[test]
    fn reads_builtin_view_files() {
        let v = CustomView::parse(BUILTIN).unwrap();
        assert_eq!(v.name, "Errors & warnings");
        assert_eq!(v.description, "Mine");
        assert_eq!(v.paths(), ["Application", "System"]);
        assert!(v.query.starts_with("<QueryList>") && v.query.ends_with("</QueryList>"));
    }

    #[test]
    fn round_trips() {
        let v = CustomView::parse(BUILTIN).unwrap();
        let again = CustomView::parse(&v.to_xml()).unwrap();
        assert_eq!(v, again);
        assert!(CustomView::parse("<nope/>").is_none());
    }

    #[test]
    fn administrative_events_covers_each_log() {
        let v = administrative_events(&["Application".into(), "Microsoft-Windows-X/Admin".into()]);
        assert_eq!(v.paths(), ["Application", "Microsoft-Windows-X/Admin"]);
        assert!(v.query.contains("Level=1 or Level=2 or Level=3"));
    }

    #[test]
    fn picks_free_file_names() {
        assert_eq!(new_file_name(&[]), "View_0.xml");
        assert_eq!(
            new_file_name(&["view_0.xml".into(), "View_1.xml".into()]),
            "View_2.xml"
        );
    }
}
