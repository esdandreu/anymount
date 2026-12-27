pub fn parse_local_source(source: &str) -> Option<(&str, Option<&str>)> {
    fn valid_component(value: &str) -> bool {
        !value.is_empty()
            && value != "."
            && value != ".."
            && !value.contains('\0')
    }

    if let Some(root) = source.strip_prefix("root:") {
        let (root_key, child_name) = root.split_once('/')?;
        let bytes = root_key.as_bytes();
        if bytes.len() != 36
            || !bytes.iter().enumerate().all(|(index, byte)| match index {
                8 | 13 | 18 | 23 => *byte == b'-',
                14 => *byte == b'4',
                19 => matches!(*byte, b'8' | b'9' | b'a' | b'b' | b'A' | b'B'),
                _ => byte.is_ascii_hexdigit(),
            })
            || !valid_component(child_name)
            || child_name.contains(['/', '\\'])
        {
            return None;
        }
        return Some((root_key, Some(child_name)));
    }

    let bytes = source.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\');
    let unc = source.starts_with("\\\\") || source.starts_with("//");
    let unix = source.starts_with('/') && !unc;
    if !drive && !unc && !unix {
        return None;
    }
    let windows = drive || unc;
    let separator = |c| c == '/' || (windows && c == '\\');
    let prefix_len = if drive {
        3
    } else if unc {
        2
    } else {
        1
    };
    let relative = source[prefix_len..].trim_end_matches(separator);
    let path = &source[..prefix_len + relative.len()];
    if relative.is_empty() {
        return (!unc).then_some((path, None));
    }

    let mut parts = relative.split(separator);
    if !parts.clone().all(|part| {
        valid_component(part)
            && (!windows
                || (!part.contains([':', '*', '?', '"', '<', '>', '|'])
                    && !part.ends_with(['.', ' '])))
    }) {
        return None;
    }

    if unc {
        parts.next()?;
        parts.next()?;
        if parts.next().is_none() {
            return Some((path, None));
        }
    }

    let (parent, child) = path.rsplit_once(separator)?;
    let parent = if parent.len() < prefix_len {
        &path[..prefix_len]
    } else {
        parent
    };
    Some((parent, Some(child)))
}

#[cfg(test)]
mod tests {
    use super::parse_local_source;

    #[test]
    fn parses_portable_and_cross_platform_absolute_sources() {
        let id = "550e8400-e29b-41d4-a716-446655440000";
        assert_eq!(
            parse_local_source(&format!("root:{id}/notes")),
            Some((id, Some("notes")))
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
            assert_eq!(parse_local_source(source), Some((parent, Some(child))));
        }
        for root in ["/", "C:\\", r"\\server\share"] {
            assert_eq!(parse_local_source(root), Some((root, None)));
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
            "root:550e8400-e29b-11d4-a716-446655440000/notes",
            "root:550e8400-e29b-41d4-c716-446655440000/notes",
            "root:550e8400-e29b-41d4-a716-446655440000/..",
            "root:550e8400-e29b-41d4-a716-446655440000/a\\b",
            "binding:550e8400-e29b-41d4-a716-446655440000/notes",
        ] {
            assert_eq!(parse_local_source(source), None, "{source}");
        }
    }
}
