//! A very small VDF reader/writer.
//!
//! Steam stores its configuration in Valve Key Values — a tree of quoted
//! keys, blocks (`{ … }`) and values. This module is enough to read and
//! change the files the program has to touch:
//!
//! * `config\loginusers.vdf` (the accounts of this Steam installation),
//! * `config\config.vdf` (the installation wide settings),
//! * `%LOCALAPPDATA%\Steam\local.vdf` (the per user settings).

/// A node of a VDF tree.
#[derive(Debug, Clone)]
pub enum Node {
    /// A key with a value (`"key" "value"`).
    Value(String),
    /// A key with a block of children (`"key" { … }`).
    Block(Vec<(String, Node)>),
}

impl Node {
    /// An empty block.
    pub fn block() -> Node {
        Node::Block(Vec::new())
    }

    /// The children of a block.
    pub fn children(&mut self) -> Option<&mut Vec<(String, Node)>> {
        match self {
            Node::Block(children) => Some(children),
            Node::Value(_) => None,
        }
    }

    /// The child with that name (the name is compared case insensitively,
    /// like Steam does).
    pub fn child(&mut self, key: &str) -> Option<&mut Node> {
        let children = self.children()?;
        children
            .iter_mut()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, node)| node)
    }

    /// Sets a value.
    pub fn set_value(&mut self, key: &str, value: &str) {
        if let Some(children) = self.children() {
            if let Some(entry) = children.iter_mut().find(|(name, _)| name.as_str() == key) {
                entry.1 = Node::Value(value.to_string());
            } else {
                children.push((key.to_string(), Node::Value(value.to_string())));
            }
        }
    }

    /// Makes sure that `key` is a block (and creates it when it is missing).
    pub fn set_block(&mut self, key: &str) {
        if let Some(children) = self.children() {
            if let Some(entry) = children.iter_mut().find(|(name, _)| name.as_str() == key) {
                if matches!(entry.1, Node::Block(_)) {
                    return;
                }
                entry.1 = Node::block();
            } else {
                children.push((key.to_string(), Node::block()));
            }
        }
    }
}

/// Parses a VDF text into a tree.
///
/// The root of a Steam file can have **several** keys — `config.vdf` for
/// example starts with `"InstallConfigStore"` and continues with
/// `"SDL_GamepadBind"`, `"streaming"`, `"UpdateRates"`, `"WebStorage"` and
/// `"system"`. All of them are kept, otherwise the parts that are written
/// back would be lost.
pub fn parse(text: &str) -> Option<Node> {
    let chars: Vec<char> = text.chars().collect();
    let mut pos = 0usize;

    // Reads a quoted string, a bare word or a brace.
    //
    // Every call consumes at least one character — otherwise the parser
    // would loop forever on a broken file.
    fn read_token(chars: &[char], pos: &mut usize) -> Option<String> {
        while *pos < chars.len() && chars[*pos].is_whitespace() {
            *pos += 1;
        }
        if *pos >= chars.len() {
            return None;
        }
        if chars[*pos] == '"' {
            *pos += 1;
            let mut out = String::new();
            while *pos < chars.len() {
                let c = chars[*pos];
                *pos += 1;
                if c == '"' {
                    return Some(out);
                }
                if c == '\\' && *pos < chars.len() {
                    let escaped = chars[*pos];
                    *pos += 1;
                    out.push(match escaped {
                        'n' => '\n',
                        't' => '\t',
                        other => other,
                    });
                    continue;
                }
                out.push(c);
            }
            return Some(out);
        }
        if chars[*pos] == '{' || chars[*pos] == '}' {
            let brace = chars[*pos].to_string();
            *pos += 1;
            return Some(brace);
        }
        let start = *pos;
        while *pos < chars.len()
            && !chars[*pos].is_whitespace()
            && chars[*pos] != '{'
            && chars[*pos] != '}'
        {
            *pos += 1;
        }
        if *pos == start {
            // A character we do not understand — skip it.
            *pos += 1;
            return Some(String::new());
        }
        Some(chars[start..*pos].iter().collect())
    }

    // Reads the body of a block (the opening brace is already consumed).
    fn read_block(chars: &[char], pos: &mut usize) -> Option<Node> {
        let mut children: Vec<(String, Node)> = Vec::new();
        loop {
            let key = read_token(chars, pos)?;
            if key == "}" {
                return Some(Node::Block(children));
            }
            if key == "{" || key.is_empty() {
                continue;
            }
            let value = read_token(chars, pos)?;
            match value.as_str() {
                "{" => {
                    let block = read_block(chars, pos)?;
                    children.push((key, block));
                }
                "}" => {
                    // A key without a value — the block ends here.
                    children.push((key, Node::Value(String::new())));
                    return Some(Node::Block(children));
                }
                _ => children.push((key, Node::Value(value))),
            }
        }
    }

    // The root of the file: a list of keys, every one of them with a block
    // or a value.
    let mut root: Vec<(String, Node)> = Vec::new();
    loop {
        while pos < chars.len() && chars[pos].is_whitespace() {
            pos += 1;
        }
        if pos >= chars.len() {
            break;
        }
        let key = read_token(&chars, &mut pos)?;
        if key.is_empty() {
            continue;
        }
        if key == "}" {
            // A closing brace without a block — ignore it.
            continue;
        }
        let value = read_token(&chars, &mut pos)?;
        match value.as_str() {
            "{" => {
                let block = read_block(&chars, &mut pos)?;
                root.push((key, block));
            }
            "}" => {
                root.push((key, Node::Value(String::new())));
                break;
            }
            _ => root.push((key, Node::Value(value))),
        }
    }

    if root.is_empty() {
        None
    } else {
        Some(Node::Block(root))
    }
}

/// Escapes a value so that it can be written into a VDF file.
#[allow(dead_code)]
fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

/// Writes a VDF tree (the format Steam uses: tabs and quoted keys).
#[allow(dead_code)]
pub fn write(node: &Node) -> String {
    fn write_node(node: &Node, depth: usize, out: &mut String) {
        let indent = "\t".repeat(depth);
        match node {
            Node::Value(value) => {
                out.push_str(&indent);
                out.push('"');
                out.push_str(&escape(value));
                out.push_str("\"\n");
            }
            Node::Block(children) => {
                for (key, child) in children {
                    out.push_str(&indent);
                    out.push('"');
                    out.push_str(&escape(key));
                    out.push('"');
                    match child {
                        Node::Value(value) => {
                            out.push_str("\t\t\"");
                            out.push_str(&escape(value));
                            out.push_str("\"\n");
                        }
                        Node::Block(_) => {
                            out.push('\n');
                            out.push_str(&indent);
                            out.push_str("{\n");
                            write_node(child, depth + 1, out);
                            out.push_str(&indent);
                            out.push_str("}\n");
                        }
                    }
                }
            }
        }
    }

    let mut out = String::new();
    write_node(node, 0, &mut out);
    out
}

/// The number of keys of a tree (the root counts as one).
///
/// It is used to check that writing a file back did not lose anything.
#[allow(dead_code)]
pub fn count_keys(node: &Node) -> usize {
    match node {
        Node::Value(_) => 1,
        Node::Block(children) => {
            1 + children
                .iter()
                .map(|(_, child)| count_keys(child))
                .sum::<usize>()
        }
    }
}

// ----------------------------------------------------------------------------
// Surgical editing
// ----------------------------------------------------------------------------
//
// The files of Steam (`config\config.vdf`, `config\loginusers.vdf`) are
// written by Steam itself — with *its* formatting and *its* escaping. If
// the program writes them back from a parsed tree, every value changes
// (a backslash becomes `\\`, the order of the keys stays, but the file is
// no longer byte-identical) and Steam sometimes does not read it.
//
// So the values are changed *in place*: only the value of the key is
// replaced, everything else stays exactly as it was.

/// The position of the `{` that opens the block of `key` and the position of
/// the `}` that closes it.
fn find_block(text: &str, key: &str) -> Option<(usize, usize)> {
    let needle = format!("\"{key}\"");
    let mut from = 0usize;
    while let Some(pos) = text[from..].find(&needle) {
        let key_pos = from + pos;
        // The block starts behind the key: skip the whitespace and look for
        // the `{`.
        let mut i = key_pos + needle.len();
        while i < text.len() && text.as_bytes()[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < text.len() && text.as_bytes()[i] == b'{' {
            let end = find_matching_brace(text, i)?;
            return Some((i, end));
        }
        from = key_pos + needle.len();
    }
    None
}

/// The position of the `}` that closes the block that starts at `start`.
fn find_matching_brace(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                // Skip a quoted string (a `}` inside a value does not count).
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'"' {
                        break;
                    }
                    i += 1;
                }
            }
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The end of the quoted string that starts at `start` (the opening quote).
fn end_of_quoted(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 1,
            b'"' => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

/// Sets the value of `key` in the block `path` — directly in the text.
///
/// `path` is the list of block names, for example
/// `["InstallConfigStore", "WebStorage", "Auth"]`.
///
/// The key is added when it is missing. The value is escaped the way Steam
/// does it (a `"` and a `\`).
pub fn set_value_in_text(
    text: &str,
    path: &[&str],
    key: &str,
    value: &str,
) -> Result<String, String> {
    // Find the block.
    let (mut body_start, mut body_end) = (0usize, text.len());
    for name in path {
        let (start, end) = find_block(text, name)
            .ok_or_else(|| format!("the block '{}' is not in the file", name))?;
        body_start = start + 1;
        body_end = end;
    }

    let body = &text[body_start..body_end];
    let needle = format!("\"{key}\"");
    if let Some(pos) = body.find(&needle) {
        // The value is the next quoted string behind the key.
        let key_pos = body_start + pos;
        let mut i = key_pos + needle.len();
        let bytes = text.as_bytes();
        while i < bytes.len() && bytes[i] != b'"' {
            i += 1;
        }
        let value_start = i;
        let value_end = end_of_quoted(text, value_start)
            .ok_or_else(|| format!("the value of '{key}' is broken"))?;
        let mut updated = text.to_string();
        updated.replace_range(value_start + 1..value_end, &escape_value(value));
        return Ok(updated);
    }

    // The key is missing — add it at the end of the block.
    let indent = "\t".repeat(path.len() + 1);
    let entry = format!("{indent}\"{key}\"\t\t\"{}\"\n", escape_value(value));
    let mut updated = text.to_string();
    updated.insert_str(body_end, &entry);
    Ok(updated)
}

/// Escapes a value the way Steam writes it.
fn escape_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

/// The node at that path (`["Steam", "ConnectCache"]`).
pub fn get<'a>(node: &'a Node, path: &[&str]) -> Option<&'a Node> {
    let mut current = node;
    for step in path {
        current = match current {
            Node::Block(children) => children
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(step))
                .map(|(_, node)| node)?,
            Node::Value(_) => return None,
        };
    }
    Some(current)
}

/// The value at that path.
#[allow(dead_code)]
pub fn get_value(node: &Node, path: &[&str]) -> Option<String> {
    match get(node, path)? {
        Node::Value(value) => Some(value.clone()),
        Node::Block(_) => None,
    }
}

/// The node at that path — created when it does not exist yet.
pub fn ensure_block_path<'a>(node: &'a mut Node, path: &[&str]) -> &'a mut Node {
    let mut current = node;
    for step in path {
        current.set_block(step);
        current = current.child(step).expect("the block was just created");
    }
    current
}

/// Sets the value at that path (the path is created when needed).
#[allow(dead_code)]
pub fn set_value(node: &mut Node, path: &[&str], value: &str) {
    if path.is_empty() {
        return;
    }
    let (parents, last) = path.split_at(path.len() - 1);
    let block = ensure_block_path(node, parents);
    block.set_value(last[0], value);
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\"MachineUserConfigStore\"\n{\n\t\"Software\"\n\t{\n\t\t\"Valve\"\n\t\t{\n\t\t\t\"Steam\"\n\t\t\t{\n\t\t\t\t\"ConnectCache\"\n\t\t\t\t{\n\t\t\t\t\t\"500e227a1\"\t\t\"01000000abcd\"\n\t\t\t\t}\n\t\t\t}\n\t\t}\n\t}\n}\n";

    #[test]
    fn a_vdf_is_parsed() {
        let root = parse(SAMPLE).expect("the vdf is parsed");
        assert_eq!(
            get_value(
                &root,
                &[
                    "MachineUserConfigStore",
                    "Software",
                    "Valve",
                    "Steam",
                    "ConnectCache",
                    "500e227a1"
                ]
            )
            .as_deref(),
            Some("01000000abcd")
        );
    }

    #[test]
    fn a_vdf_is_written_again() {
        let mut root = parse(SAMPLE).expect("the vdf is parsed");
        set_value(
            &mut root,
            &[
                "MachineUserConfigStore",
                "Software",
                "Valve",
                "Steam",
                "ConnectCache",
                "500e227a1",
            ],
            "01000000ffff",
        );
        let written = write(&root);
        assert!(written.contains("\"500e227a1\""));
        assert!(written.contains("\"01000000ffff\""));
        // And it can be read again.
        let reparsed = parse(&written).expect("the written vdf is parsed");
        assert_eq!(
            get_value(
                &reparsed,
                &[
                    "MachineUserConfigStore",
                    "Software",
                    "Valve",
                    "Steam",
                    "ConnectCache",
                    "500e227a1"
                ]
            )
            .as_deref(),
            Some("01000000ffff")
        );
    }

    #[test]
    fn a_missing_path_is_created() {
        let mut root = parse(SAMPLE).expect("the vdf is parsed");
        set_value(
            &mut root,
            &[
                "MachineUserConfigStore",
                "Software",
                "Valve",
                "Steam",
                "New",
            ],
            "x",
        );
        let written = write(&root);
        let reparsed = parse(&written).expect("the written vdf is parsed");
        assert_eq!(
            get_value(
                &reparsed,
                &[
                    "MachineUserConfigStore",
                    "Software",
                    "Valve",
                    "Steam",
                    "New"
                ]
            )
            .as_deref(),
            Some("x")
        );
    }

    #[test]
    fn a_broken_vdf_does_not_loop_forever() {
        assert!(parse("\"a\" { \"b\" ").is_none());
        assert!(parse("").is_none());
        assert!(parse("}}}").is_none());
    }

    #[test]
    fn every_root_key_is_kept() {
        // The real `config.vdf` has several keys at the root.
        let text = "\"InstallConfigStore\"\n{\n\t\"Software\"\n\t{\n\t\t\"Valve\" \"1\"\n\t}\n}\n\"WebStorage\"\n{\n\t\"Auth\"\n\t{\n\t\t\"AlwaysShowUserChooser\" \"1\"\n\t}\n}\n\"system\"\n{\n\t\"AccountHasLoggedIn\" \"1\"\n}\n";
        let root = parse(text).expect("the vdf is parsed");
        assert_eq!(
            get_value(&root, &["InstallConfigStore", "Software", "Valve"]).as_deref(),
            Some("1")
        );
        assert_eq!(
            get_value(&root, &["WebStorage", "Auth", "AlwaysShowUserChooser"]).as_deref(),
            Some("1")
        );
        assert_eq!(
            get_value(&root, &["system", "AccountHasLoggedIn"]).as_deref(),
            Some("1")
        );

        // And writing it back does not lose any of them.
        let written = write(&root);
        let reparsed = parse(&written).expect("the written vdf is parsed");
        assert_eq!(
            get_value(&reparsed, &["WebStorage", "Auth", "AlwaysShowUserChooser"]).as_deref(),
            Some("1")
        );
        assert_eq!(count_keys(&reparsed), count_keys(&root));
    }

    #[test]
    fn a_value_is_changed_in_place() {
        // The structure of the real `config.vdf`.
        let text = "\"InstallConfigStore\"\n{\n\t\"Software\"\n\t{\n\t\t\"Valve\"\n\t\t{\n\t\t\t\"Steam\"\n\t\t\t{\n\t\t\t\t\"Accounts\"\n\t\t\t\t{\n\t\t\t\t\t\"hues0nh0xdk\"\n\t\t\t\t\t{\n\t\t\t\t\t\t\"SteamID\"\t\t\"76561198887190131\"\n\t\t\t\t\t}\n\t\t\t\t}\n\t\t\t}\n\t\t}\n\t}\n\t\"WebStorage\"\n\t{\n\t\t\"Auth\"\n\t\t{\n\t\t\t\"AlwaysShowUserChooser\"\t\t\"1\"\n\t\t}\n\t}\n\t\"system\"\n\t{\n\t\t\"AccountHasLoggedIn\"\t\t\"1\"\n\t}\n}\n";
        let updated = set_value_in_text(
            text,
            &["InstallConfigStore", "WebStorage", "Auth"],
            "AlwaysShowUserChooser",
            "0",
        )
        .expect("the value is changed");
        assert!(updated.contains("\"AlwaysShowUserChooser\"\t\t\"0\""));
        // The rest of the file is untouched.
        assert!(updated.contains("\"SteamID\"\t\t\"76561198887190131\""));
        assert!(updated.contains("\"AccountHasLoggedIn\"\t\t\"1\""));
        assert_eq!(updated.len(), text.len());
    }

    #[test]
    fn a_missing_key_is_added() {
        let text = "\"users\"\n{\n\t\"1\"\n\t{\n\t\t\"AccountName\"\t\t\"x\"\n\t}\n}\n";
        let updated =
            set_value_in_text(text, &["users", "1"], "AutoLogin", "1").expect("the key is added");
        assert!(updated.contains("\"AutoLogin\"\t\t\"1\""));
        assert!(updated.contains("\"AccountName\"\t\t\"x\""));
    }

    #[test]
    fn a_value_with_quotes_and_backslashes_survives() {
        let text = "\"root\"\n{\n\t\"path\" \"c:\\\\program files\\\\steam\"\n\t\"json\" \"{\\\"a\\\":1}\"\n}\n";
        let root = parse(text).expect("the vdf is parsed");
        assert_eq!(
            get_value(&root, &["root", "path"]).as_deref(),
            Some("c:\\program files\\steam")
        );
        assert_eq!(
            get_value(&root, &["root", "json"]).as_deref(),
            Some("{\"a\":1}")
        );
        let written = write(&root);
        let reparsed = parse(&written).expect("the written vdf is parsed");
        assert_eq!(
            get_value(&reparsed, &["root", "path"]).as_deref(),
            Some("c:\\program files\\steam")
        );
        assert_eq!(
            get_value(&reparsed, &["root", "json"]).as_deref(),
            Some("{\"a\":1}")
        );
    }
}
