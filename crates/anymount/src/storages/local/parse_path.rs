#[derive(Debug, PartialEq, Eq)]
pub struct ParsedPath<'a> {
    pub root_key: &'a str,
    pub child_name: Option<&'a str>,
}

pub fn parse_path(path: &str) -> Option<ParsedPath<'_>> {
    if let Some(root) = path.strip_prefix("root:") {
        return match root.split_once('/') {
            Some((root_key, child_name)) => (is_uuid_v4(root_key)
                && valid_component(child_name)
                && !child_name.contains(['/', '\\']))
            .then_some(ParsedPath {
                root_key,
                child_name: Some(child_name),
            }),
            // Keep root bindings separate from legacy parent bindings.
            None => is_uuid_v4(root).then_some(ParsedPath {
                root_key: path,
                child_name: None,
            }),
        };
    }

    let (prefix_len, windows, root_components) = match path.as_bytes() {
        [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic() => {
            (3, true, 0)
        }
        [b'\\', b'\\', ..] | [b'/', b'/', ..] => (2, true, 2),
        [b'/', ..] => (1, false, 0),
        _ => return None,
    };
    let separator = |c| c == '/' || (windows && c == '\\');
    let relative = path[prefix_len..].trim_end_matches(separator);
    let path = &path[..prefix_len + relative.len()];

    let mut component_count = 0;
    for part in relative.split_terminator(separator) {
        if !valid_component(part)
            || (windows
                && (part.contains([':', '*', '?', '"', '<', '>', '|'])
                    || part.ends_with(['.', ' '])))
        {
            return None;
        }
        component_count += 1;
    }

    if component_count < root_components {
        return None;
    }
    if component_count == root_components {
        return Some(ParsedPath {
            root_key: path,
            child_name: None,
        });
    }

    let (parent, child_name) = path.rsplit_once(separator)?;
    Some(ParsedPath {
        root_key: &path[..parent.len().max(prefix_len)],
        child_name: Some(child_name),
    })
}

fn is_uuid_v4(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            14 => byte == b'4',
            19 => {
                matches!(byte.to_ascii_lowercase(), b'8' | b'9' | b'a' | b'b')
            }
            _ => byte.is_ascii_hexdigit(),
        })
}

fn valid_component(value: &str) -> bool {
    !value.is_empty() && value != "." && value != ".." && !value.contains('\0')
}

#[cfg(test)]
mod tests {
    use super::{ParsedPath, parse_path};

    #[test]
    fn parses_portable_and_cross_platform_absolute_sources() {
        let id = "550e8400-e29b-41d4-a716-446655440000";
        let root = format!("root:{id}");
        assert_eq!(
            parse_path(&root),
            Some(ParsedPath {
                root_key: &root,
                child_name: None,
            })
        );
        assert_eq!(
            parse_path(&format!("root:{id}/notes")),
            Some(ParsedPath {
                root_key: id,
                child_name: Some("notes"),
            })
        );
        for (source, parent, child) in [
            ("/notes", "/", "notes"),
            ("/home/user/notes", "/home/user", "notes"),
            ("/home/user:work/notes:old/", "/home/user:work", "notes:old"),
            (r"C:\notes", "C:\\", "notes"),
            (r"C:\Users\notes", r"C:\Users", "notes"),
            ("C:/Users/notes", "C:/Users", "notes"),
            (r"C:\Users/notes", r"C:\Users", "notes"),
            (r"\\server\share\notes", r"\\server\share", "notes"),
            ("//server/share/notes", "//server/share", "notes"),
        ] {
            assert_eq!(
                parse_path(source),
                Some(ParsedPath {
                    root_key: parent,
                    child_name: Some(child),
                })
            );
        }
        for root in ["/", "C:\\", r"\\server\share"] {
            assert_eq!(
                parse_path(root),
                Some(ParsedPath {
                    root_key: root,
                    child_name: None,
                })
            );
        }
    }

    #[test]
    fn rejects_invalid_sources_and_traversal() {
        for source in [
            "notes",
            "/../notes",
            "/a/./notes",
            "/a//notes",
            r"C:notes",
            r"C:\..\notes",
            r"C:\a..\notes",
            r"\\server",
            r"\\?\C:\notes",
            r"C:\parent\name:stream",
            "root:550e8400-e29b-41d4-c716-446655440000",
            "root:550e8400-e29b-41d4-a716-446655440000/",
            "root:550e8400-e29b-11d4-a716-446655440000/notes",
            "root:550e8400-e29b-41d4-c716-446655440000/notes",
            "root:550e8400-e29b-41d4-a716-446655440000/..",
            "root:550e8400-e29b-41d4-a716-446655440000/a\\b",
            "binding:550e8400-e29b-41d4-a716-446655440000/notes",
        ] {
            assert_eq!(parse_path(source), None, "{source}");
        }
    }
}
