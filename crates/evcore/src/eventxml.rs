//! A small, forgiving parser for event XML, used for the Details tab's Friendly view and for copying events as
//! text. Event XML is simple (no DTDs, no namespaces that matter), so this avoids a dependency.

use crate::model::{Formatted, RowData};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Node>,
    pub text: String,
}

impl Node {
    pub fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }

    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

pub fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';') else {
            break;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if ent.starts_with("#x") => u32::from_str_radix(&ent[2..], 16)
                .ok()
                .and_then(char::from_u32),
            _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Parses XML into its root element. Malformed input gives whatever was parsed up to the problem.
pub fn parse(xml: &str) -> Option<Node> {
    let mut stack: Vec<Node> = vec![Node::default()];
    let mut rest = xml;
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            push_text(&mut stack, rest);
            break;
        };
        push_text(&mut stack, &rest[..lt]);
        rest = &rest[lt..];
        if let Some(r) = rest.strip_prefix("<!--") {
            rest = r.find("-->").map(|i| &r[i + 3..]).unwrap_or("");
            continue;
        }
        if let Some(r) = rest.strip_prefix("<![CDATA[") {
            let end = r.find("]]>").unwrap_or(r.len());
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&r[..end]);
            }
            rest = r.get(end + 3..).unwrap_or("");
            continue;
        }
        if rest.starts_with("<?") || rest.starts_with("<!") {
            rest = rest.find('>').map(|i| &rest[i + 1..]).unwrap_or("");
            continue;
        }
        let Some(gt) = find_tag_end(rest) else { break };
        let tag = &rest[1..gt];
        rest = &rest[gt + 1..];
        if let Some(name) = tag.strip_prefix('/') {
            let name = name.trim();
            // Close up to the matching element (tolerates missing end tags).
            while stack.len() > 1 {
                let node = stack.pop().expect("non-empty");
                let done = node.name == name;
                stack.last_mut().expect("root").children.push(node);
                if done {
                    break;
                }
            }
            continue;
        }
        let self_closing = tag.ends_with('/');
        let tag = tag.trim_end_matches('/');
        let (name, attrs) = parse_tag(tag);
        let node = Node {
            name,
            attrs,
            ..Default::default()
        };
        if self_closing {
            stack.last_mut().expect("root").children.push(node);
        } else {
            stack.push(node);
        }
    }
    while stack.len() > 1 {
        let node = stack.pop().expect("non-empty");
        stack.last_mut().expect("root").children.push(node);
    }
    stack
        .pop()
        .and_then(|root| root.children.into_iter().next())
}

fn find_tag_end(s: &str) -> Option<usize> {
    let mut quote = None;
    for (i, c) in s.char_indices() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None, '>') => return Some(i),
            _ => {}
        }
    }
    None
}

fn parse_tag(tag: &str) -> (String, Vec<(String, String)>) {
    let tag = tag.trim();
    let name_end = tag.find(|c: char| c.is_whitespace()).unwrap_or(tag.len());
    let name = tag[..name_end].to_string();
    let mut attrs = Vec::new();
    let mut rest = tag[name_end..].trim_start();
    while let Some(eq) = rest.find('=') {
        let key = rest[..eq].trim().to_string();
        let after = rest[eq + 1..].trim_start();
        let Some(q) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else {
            break;
        };
        let body = &after[1..];
        let Some(end) = body.find(q) else { break };
        // Skip namespace declarations; they add nothing to the Friendly view.
        if key != "xmlns" && !key.starts_with("xmlns:") {
            attrs.push((key, unescape(&body[..end])));
        }
        rest = body[end + 1..].trim_start();
    }
    (name, attrs)
}

fn push_text(stack: &mut [Node], text: &str) {
    if text.trim().is_empty() {
        return;
    }
    if let Some(top) = stack.last_mut() {
        top.text.push_str(&unescape(text.trim()));
    }
}

/// The `<Data>` values of `EventData` / `UserData`, in order.
pub fn data_strings(xml: &str) -> Vec<String> {
    let Some(root) = parse(xml) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(ed) = root.child("EventData") {
        for d in &ed.children {
            if !d.text.is_empty() {
                out.push(d.text.clone());
            }
        }
    }
    out
}

/// The Details tab's Friendly view, as indented text, close to the built-in tree.
pub fn friendly(xml: &str) -> String {
    let Some(root) = parse(xml) else {
        return xml.to_string();
    };
    let mut out = String::new();
    for section in &root.children {
        if section.name == "RenderingInfo" {
            continue;
        }
        friendly_node(section, 0, &mut out);
        out.push_str("\r\n");
    }
    out.trim_end().to_string()
}

fn friendly_node(n: &Node, depth: usize, out: &mut String) {
    let pad = "    ".repeat(depth);
    let is_data = n.name == "Data" && n.attr("Name").is_some();
    if !n.children.is_empty() || (n.text.is_empty() && depth == 0) {
        out.push_str(&format!("{pad}- {}\r\n", n.name));
        for (k, v) in &n.attrs {
            out.push_str(&format!("{pad}    [ {k}]  {v}\r\n"));
        }
        for c in &n.children {
            friendly_node(c, depth + 1, out);
        }
    } else if is_data {
        out.push_str(&format!(
            "{pad}  {}  {}\r\n",
            n.attr("Name").unwrap_or(""),
            n.text
        ));
    } else {
        if n.text.is_empty() {
            out.push_str(&format!("{pad}- {}\r\n", n.name));
        } else {
            out.push_str(&format!("{pad}  {}  {}\r\n", n.name, n.text));
        }
        for (k, v) in &n.attrs {
            out.push_str(&format!("{pad}    [ {k}]  {v}\r\n"));
        }
    }
}

/// "Copy Details as Text", in the built-in viewer's layout.
pub fn copy_text(
    log: &str,
    row: &RowData,
    f: &Formatted,
    xml: &str,
    time: &dyn Fn(u64) -> String,
) -> String {
    let user = if !f.user.is_empty() {
        f.user.clone()
    } else {
        row.user_sid.clone().unwrap_or_else(|| "N/A".into())
    };
    let log = if row.channel.is_empty() {
        log
    } else {
        &row.channel
    };
    let keywords = if f.keywords.is_empty() {
        "N/A"
    } else {
        &f.keywords
    };
    format!(
        "Log Name:      {log}\r\n\
         Source:        {}\r\n\
         Date:          {}\r\n\
         Event ID:      {}\r\n\
         Task Category: {}\r\n\
         Level:         {}\r\n\
         Keywords:      {keywords}\r\n\
         User:          {user}\r\n\
         Computer:      {}\r\n\
         Description:\r\n{}\r\n\
         Event Xml:\r\n{}\r\n",
        row.provider,
        time(row.time_created),
        row.event_id,
        f.task_category,
        row.level.label(),
        row.computer,
        f.message.replace("\r\n", "\n").replace('\n', "\r\n"),
        pretty(xml),
    )
}

/// Indents event XML one element per line, as the built-in viewer's XML view does.
pub fn pretty(xml: &str) -> String {
    let Some(root) = parse(xml) else {
        return xml.to_string();
    };
    let mut out = String::new();
    pretty_node(&root, 0, &mut out, true);
    out.trim_end().to_string()
}

fn pretty_node(n: &Node, depth: usize, out: &mut String, root: bool) {
    let pad = "  ".repeat(depth);
    out.push_str(&pad);
    out.push('<');
    out.push_str(&n.name);
    if root {
        out.push_str(" xmlns=\"http://schemas.microsoft.com/win/2004/08/events/event\"");
    }
    for (k, v) in &n.attrs {
        out.push_str(&format!(" {k}=\"{}\"", crate::filter::xml_escape(v)));
    }
    if n.children.is_empty() && n.text.is_empty() {
        out.push_str(" />\r\n");
        return;
    }
    out.push('>');
    if n.children.is_empty() {
        out.push_str(&crate::filter::xml_escape(&n.text));
    } else {
        out.push_str("\r\n");
        for c in &n.children {
            pretty_node(c, depth + 1, out, false);
        }
        out.push_str(&pad);
    }
    out.push_str(&format!("</{}>\r\n", n.name));
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System>\
        <Provider Name='Service Control Manager' Guid='{555908d1}' EventSourceName='Service Control Manager'/>\
        <EventID Qualifiers='16384'>7036</EventID><Level>4</Level>\
        <TimeCreated SystemTime='2026-12-11T10:00:00.0Z'/></System>\
        <EventData><Data Name='param1'>Windows Update &amp; more</Data><Data Name='param2'>running</Data>\
        <Binary>5700</Binary></EventData></Event>";

    #[test]
    fn parses_event_xml() {
        let root = parse(XML).unwrap();
        assert_eq!(root.name, "Event");
        let sys = root.child("System").unwrap();
        assert_eq!(
            sys.child("Provider").unwrap().attr("Name"),
            Some("Service Control Manager")
        );
        assert_eq!(sys.child("EventID").unwrap().text, "7036");
        assert_eq!(
            data_strings(XML),
            ["Windows Update & more", "running", "5700"]
        );
    }

    #[test]
    fn friendly_view_lists_fields() {
        let f = friendly(XML);
        assert!(f.contains("- System"), "{f}");
        assert!(f.contains("[ Name]  Service Control Manager"), "{f}");
        assert!(f.contains("EventID  7036"), "{f}");
        assert!(f.contains("[ Qualifiers]  16384"), "{f}");
        assert!(f.contains("param1  Windows Update & more"), "{f}");
    }

    #[test]
    fn tolerates_bad_xml() {
        assert!(parse("<a><b>text</a>").is_some());
        assert_eq!(parse("not xml"), None);
        assert_eq!(unescape("a &#x41;&#66; &bogus; &"), "a AB &bogus; &");
    }

    #[test]
    fn pretty_indents() {
        let p = pretty(XML);
        assert!(p.starts_with("<Event xmlns="), "{p}");
        assert!(p.contains("\r\n  <System>\r\n    <Provider Name="), "{p}");
        assert!(
            p.contains("<Data Name=\"param1\">Windows Update &amp; more</Data>"),
            "{p}"
        );
    }
}
