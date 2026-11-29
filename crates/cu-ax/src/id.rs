//! The textual form of an [`ElementId`] minted by this crate.
//!
//! ```text
//! <pid>[.<slot>.<generation>][@<rolehash>{/<child index>}]
//!   412.1f.9a3c01d2@5c1/0/3/12
//! ```
//!
//! * `pid` (decimal) — the owning process.
//! * `slot.generation` (hex) — a handle into the in-process registry of retained elements. This
//!   is the fast path: resolving it is a hash lookup and no IPC. The generation makes a reused
//!   slot distinguishable from the element that used to live there.
//! * `@rolehash/i/j/k` — where the element sits: child indices (decimal, through `AXChildren`)
//!   from the application element down, plus a 16-bit hash of the element's role used to reject
//!   a path that now leads somewhere else. This survives registry eviction and even a restart
//!   of the process holding the registry, as long as the UI has not been rearranged.
//!
//! Either part may be absent, but not both.

use cu_core::{ElementId, Error, Pid, Result};

/// A decoded [`ElementId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedId {
    pub pid: Pid,
    /// `(slot, generation)` in the element registry, if the id carries one.
    pub handle: Option<(u32, u32)>,
    /// Role hash and child-index path from the application element, if the id carries one.
    pub path: Option<(u16, Vec<u32>)>,
}

/// 16-bit FNV-1a fold of a role name.
pub fn role_hash(role: &str) -> u16 {
    let mut h: u32 = 0x811c_9dc5;
    for b in role.bytes() {
        h = (h ^ u32::from(b)).wrapping_mul(0x0100_0193);
    }
    ((h >> 16) ^ (h & 0xffff)) as u16
}

/// Encode an id. `path` is the already-joined suffix (`""` for the application element,
/// `"/0/3"` for a descendant), as built incrementally while walking.
pub fn encode(pid: Pid, handle: Option<(u32, u32)>, path: Option<(u16, &str)>) -> ElementId {
    use std::fmt::Write;
    let mut s = String::with_capacity(28 + path.map_or(0, |(_, p)| p.len()));
    let _ = write!(s, "{pid}");
    if let Some((slot, generation)) = handle {
        let _ = write!(s, ".{slot:x}.{generation:x}");
    }
    if let Some((hash, path)) = path {
        let _ = write!(s, "@{hash:x}{path}");
    }
    ElementId(s)
}

/// The part of an id from its `@` on (`@<rolehash>{/<index>}`), if it has one. This is what
/// the registry remembers per element, so a later id for the same element can carry its path.
pub fn tail_of(id: &str) -> Option<&str> {
    id.find('@').map(|at| &id[at..])
}

/// Encode an id from a registry handle and a remembered [tail](tail_of).
pub fn with_tail(pid: Pid, handle: (u32, u32), tail: Option<&str>) -> ElementId {
    let mut id = encode(pid, Some(handle), None);
    if let Some(tail) = tail {
        id.0.push_str(tail);
    }
    id
}

/// Append one child index to a path suffix.
pub fn push_index(path: &str, index: u32) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(path.len() + 6);
    s.push_str(path);
    let _ = write!(s, "/{index}");
    s
}

/// Join child indices into a path suffix.
pub fn join_path(indices: &[u32]) -> String {
    indices.iter().fold(String::new(), |acc, &i| push_index(&acc, i))
}

/// Decode an id produced by [`encode`]. Anything else is `Error::InvalidArgument`.
pub fn parse(id: &ElementId) -> Result<ParsedId> {
    let bad = || Error::InvalidArgument(format!("not an accessibility element id: {:?}", id.as_str()));
    let s = id.as_str();
    let (head, tail) = match s.split_once('@') {
        Some((h, t)) => (h, Some(t)),
        None => (s, None),
    };
    let mut parts = head.split('.');
    let pid: Pid = parts.next().and_then(|p| p.parse().ok()).ok_or_else(bad)?;
    let handle = match (parts.next(), parts.next(), parts.next()) {
        (None, None, None) => None,
        (Some(slot), Some(generation), None) => Some((
            u32::from_str_radix(slot, 16).map_err(|_| bad())?,
            u32::from_str_radix(generation, 16).map_err(|_| bad())?,
        )),
        _ => return Err(bad()),
    };
    let path = match tail {
        None => None,
        Some(t) => {
            let mut segments = t.split('/');
            let hash = segments.next().and_then(|h| u16::from_str_radix(h, 16).ok()).ok_or_else(bad)?;
            let indices =
                segments.map(|i| i.parse::<u32>().map_err(|_| bad())).collect::<Result<Vec<_>>>()?;
            Some((hash, indices))
        }
    };
    if pid < 0 || (handle.is_none() && path.is_none()) {
        return Err(bad());
    }
    Ok(ParsedId { pid, handle, path })
}

/// The owning process of an id, without decoding the rest of it.
pub fn pid_of(id: &ElementId) -> Result<Pid> {
    let s = id.as_str();
    let end = s.find(['.', '@']).unwrap_or(s.len());
    let rest = &s[end..];
    match s[..end].parse::<Pid>() {
        Ok(pid) if pid >= 0 && !rest.is_empty() && s.as_bytes()[0].is_ascii_digit() => Ok(pid),
        _ => Err(Error::InvalidArgument(format!("not an accessibility element id: {s:?}"))),
    }
}

/// The registry handle `(slot, generation)` of an id, if it carries one. This is the part that
/// identifies the *element* (the path part says where it currently sits), so it is what
/// snapshots are compared by.
pub fn handle_of(id: &str) -> Option<(u32, u32)> {
    let head = id.split_once('@').map_or(id, |(h, _)| h);
    let mut parts = head.split('.');
    let (_pid, slot, generation) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    Some((u32::from_str_radix(slot, 16).ok()?, u32::from_str_radix(generation, 16).ok()?))
}

/// The path suffix of an id (`""` for the application element, `"/0/3"` below it), if it
/// carries one.
pub fn path_of(id: &str) -> Option<&str> {
    let (_, tail) = id.split_once('@')?;
    Some(tail.find('/').map_or("", |i| &tail[i..]))
}

/// The text that identifies the element regardless of where it sits: the `pid.slot.generation`
/// head when the id has a registry handle, the whole id otherwise (path-only ids, and ids
/// minted by other backends).
pub fn identity(id: &str) -> &str {
    match id.split_once('@') {
        Some((head, _)) if head.contains('.') => head,
        _ => id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_every_form() {
        let h = role_hash("AXButton");
        let full = encode(412, Some((0x1f, 0x9a3c_01d2)), Some((h, "/0/3/12")));
        assert_eq!(full.as_str(), format!("412.1f.9a3c01d2@{h:x}/0/3/12"));
        assert_eq!(
            parse(&full).unwrap(),
            ParsedId { pid: 412, handle: Some((0x1f, 0x9a3c_01d2)), path: Some((h, vec![0, 3, 12])) }
        );

        let handle_only = encode(7, Some((0, u32::MAX)), None);
        assert_eq!(handle_only.as_str(), "7.0.ffffffff");
        assert_eq!(
            parse(&handle_only).unwrap(),
            ParsedId { pid: 7, handle: Some((0, u32::MAX)), path: None }
        );

        let app_root = encode(7, None, Some((h, "")));
        assert_eq!(parse(&app_root).unwrap(), ParsedId { pid: 7, handle: None, path: Some((h, vec![])) });
    }

    #[test]
    fn rejects_garbage() {
        for bad in [
            "",
            "abc",
            "12",
            "12.3",
            "12.3.4.5",
            "12.zz.1",
            "-4.1.1",
            "12@",
            "12@zz",
            "12@1f/",
            "12@1f/x",
            "12@1f/-1",
            "12.1.1@1f//2",
            "mock-1",
        ] {
            assert!(
                matches!(parse(&ElementId::new(bad)), Err(Error::InvalidArgument(_))),
                "{bad:?} should not parse"
            );
        }
    }

    #[test]
    fn cheap_accessors_agree_with_parse() {
        let h = role_hash("AXButton");
        let full = encode(412, Some((0x1f, 0x9a3c_01d2)), Some((h, "/0/3/12")));
        assert_eq!(pid_of(&full).unwrap(), 412);
        assert_eq!(handle_of(full.as_str()), Some((0x1f, 0x9a3c_01d2)));
        assert_eq!(path_of(full.as_str()), Some("/0/3/12"));
        assert_eq!(identity(full.as_str()), "412.1f.9a3c01d2");

        let root = encode(7, None, Some((h, "")));
        assert_eq!(pid_of(&root).unwrap(), 7);
        assert_eq!(handle_of(root.as_str()), None);
        assert_eq!(path_of(root.as_str()), Some(""));
        assert_eq!(identity(root.as_str()), root.as_str());

        let handle_only = encode(7, Some((3, 4)), None);
        assert_eq!(handle_of(handle_only.as_str()), Some((3, 4)));
        assert_eq!(path_of(handle_only.as_str()), None);
        assert_eq!(identity(handle_only.as_str()), "7.3.4");

        assert_eq!(tail_of(full.as_str()), Some(format!("@{h:x}/0/3/12").as_str()));
        assert_eq!(tail_of(handle_only.as_str()), None);
        assert_eq!(with_tail(412, (0x1f, 0x9a3c_01d2), tail_of(full.as_str())), full);
        assert_eq!(with_tail(7, (3, 4), None), handle_only);

        assert_eq!(identity("mock-3"), "mock-3");
        assert_eq!(handle_of("mock-3"), None);
        for bad in ["", "abc", "12", "-4.1.1", "mock-1", ".1.2", "@1f"] {
            assert!(pid_of(&ElementId::new(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn path_helpers() {
        assert_eq!(push_index("", 4), "/4");
        assert_eq!(push_index("/4", 10), "/4/10");
        assert_eq!(join_path(&[]), "");
        assert_eq!(join_path(&[1, 2, 3]), "/1/2/3");
    }

    #[test]
    fn role_hash_separates_common_roles() {
        let roles = [
            "AXApplication",
            "AXWindow",
            "AXButton",
            "AXGroup",
            "AXStaticText",
            "AXTextField",
            "AXTextArea",
            "AXScrollArea",
            "AXMenuBar",
            "AXMenuBarItem",
            "AXMenu",
            "AXMenuItem",
            "AXCheckBox",
            "AXRadioButton",
            "AXRow",
            "AXCell",
            "AXTable",
            "AXOutline",
            "AXList",
            "AXImage",
            "AXLink",
            "AXWebArea",
            "AXToolbar",
            "AXTabGroup",
            "AXPopUpButton",
            "AXSplitGroup",
            "AXSlider",
            "AXUnknown",
        ];
        let mut seen = std::collections::HashSet::new();
        for r in roles {
            assert!(seen.insert(role_hash(r)), "collision on {r}");
        }
        assert_eq!(role_hash("AXButton"), role_hash("AXButton"));
    }
}
