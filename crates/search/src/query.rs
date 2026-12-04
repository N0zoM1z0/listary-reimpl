//! User query parsing.
//!
//! Grammar (compatible with the reference application's file search box):
//!
//! * Tokens are separated by spaces, tabs, `\`, `/` and `:`.
//! * A token followed by `\` or `/` is a folder part. Consecutive folder
//!   parts form one ordered group: `proj\src\ main` searches `main` inside
//!   a folder matching `src` below a folder matching `proj`.
//! * `x:` directly followed by `\` or `/` restricts the search to drive
//!   `x:\` (`c:\ notes`).
//! * Any other `word:` names a search filter (`doc: report`).
//! * Remaining tokens are joined with spaces into the name query.

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedQuery {
    /// Text matched against entry names.
    pub name_query: String,
    /// Ordered folder-part groups; every group must match the ancestors.
    pub folder_parts: Vec<Vec<String>>,
    /// `C:\` style drive restriction.
    pub drive_root: Option<String>,
    /// Filter keywords such as `doc` from `doc:`.
    pub filters: Vec<String>,
}

const PATH_SEPS: [char; 2] = ['\\', '/'];

fn is_delim(c: char) -> bool {
    matches!(c, '\\' | '/' | ' ' | '\t' | ':')
}

pub fn parse(query: &str) -> ParsedQuery {
    let mut out = ParsedQuery::default();
    if !query.contains(PATH_SEPS) && !query.contains(':') {
        out.name_query = query.to_string();
        return out;
    }
    let chars: Vec<char> = query.chars().collect();
    let skip = |from: usize| (from..chars.len()).find(|&i| !is_delim(chars[i]));
    let mut words: Vec<String> = Vec::new();
    let mut group: Vec<String> = Vec::new();
    let mut pos = skip(0);
    while let Some(start) = pos {
        let end = (start + 1..chars.len()).find(|&i| is_delim(chars[i]));
        let Some(end) = end else {
            words.push(chars[start..].iter().collect());
            break;
        };
        let token: String = chars[start..end].iter().collect();
        let delim = chars[end];
        if PATH_SEPS.contains(&delim) {
            group.push(token);
        } else {
            if !group.is_empty() {
                out.folder_parts.push(std::mem::take(&mut group));
            }
            if delim == ':' {
                if chars.get(end + 1).is_some_and(|c| PATH_SEPS.contains(c)) {
                    out.drive_root = Some(format!("{token}:\\"));
                } else {
                    out.filters.push(token);
                }
            } else {
                words.push(token);
            }
        }
        pos = skip(end + 1);
        // A run of several delimiters closes the current folder group.
        if pos != Some(end + 1) && !group.is_empty() {
            out.folder_parts.push(std::mem::take(&mut group));
        }
    }
    if !group.is_empty() {
        out.folder_parts.push(group);
    }
    out.name_query = words.join(" ");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain() {
        assert_eq!(parse("annual report").name_query, "annual report");
    }

    #[test]
    fn folder_parts_and_drive() {
        let q = parse("c:\\ proj\\src\\main");
        assert_eq!(q.drive_root.as_deref(), Some("c:\\"));
        assert_eq!(q.folder_parts, vec![vec!["proj".to_string(), "src".to_string()]]);
        assert_eq!(q.name_query, "main");

        let q = parse("docs\\ 2024 work/ plan");
        assert_eq!(q.folder_parts, vec![vec!["docs".to_string()], vec!["work".to_string()]]);
        assert_eq!(q.name_query, "2024 plan");
    }

    #[test]
    fn filters() {
        let q = parse("doc: report");
        assert_eq!(q.filters, vec!["doc".to_string()]);
        assert_eq!(q.name_query, "report");
    }
}
