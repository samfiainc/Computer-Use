//! Parsing `open` targets the way the handlers that receive them will.
//!
//! The goal is not a full URL parser but agreement with browsers (WHATWG URL) and macOS on the
//! two things the policy depends on: the scheme, and the host. Anything ambiguous is refused
//! rather than guessed.

use std::borrow::Cow;
use std::net::{Ipv4Addr, Ipv6Addr};

/// Schemes whose authority browsers repair (`https:host`, `https:///host`, `https:\\host`).
const SPECIAL: &[&str] = &["http", "https", "ftp", "ws", "wss"];

/// An open target, split.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target<'a> {
    /// Lower-cased; `file` for a bare path.
    pub scheme: String,
    /// Canonical host: lower-case, trailing dots removed, IP literals in standard form.
    pub host: Option<Cow<'a, str>>,
    /// The host had non-ASCII characters or a punycode label.
    pub idn: bool,
    /// For `file` targets, the path (percent-decoded for `file:` URLs).
    pub path: Option<Cow<'a, str>>,
}

/// Split `target` (already trimmed), or say why it is malformed.
pub(crate) fn split(target: &str) -> Result<Target<'_>, &'static str> {
    if target.is_empty() {
        return Err("empty target");
    }
    if target.chars().any(|c| c.is_control() || is_invisible(c)) {
        return Err("target contains control or invisible characters");
    }
    let scheme_len = target
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')))
        .filter(|&i| i >= 2 && target[i..].starts_with(':') && target.as_bytes()[0].is_ascii_alphabetic());
    let Some(scheme_len) = scheme_len else {
        // No scheme: a file path.
        return Ok(Target {
            scheme: "file".into(),
            host: None,
            idn: false,
            path: Some(Cow::Borrowed(target)),
        });
    };
    let scheme = target[..scheme_len].to_ascii_lowercase();
    let rest = &target[scheme_len + 1..];
    if scheme == "file" {
        return file_url(rest).map(|path| Target { scheme, host: None, idn: false, path: Some(path) });
    }
    let special = SPECIAL.contains(&scheme.as_str());
    let after_slashes = match rest.strip_prefix("//") {
        Some(after) if special => {
            // Browsers skip any further slashes: `https:///evil.test` is `https://evil.test/`.
            if after.starts_with(['/', '\\']) {
                return Err("malformed URL: extra slashes before the host");
            }
            after
        }
        Some(after) => after,
        None if special || rest.starts_with(['/', '\\']) => {
            // Browsers repair `https:host` and `https:/host` into real URLs, so a hierarchical
            // scheme without `//` is an attempt to dodge host checks.
            return Err("malformed URL: missing // after scheme");
        }
        None => return Ok(Target { scheme, host: None, idn: false, path: None }),
    };
    let authority_end = after_slashes.find(['/', '?', '#']).unwrap_or(after_slashes.len());
    let authority = &after_slashes[..authority_end];
    if authority.contains(['\\', ' ', '%']) {
        return Err("malformed URL: illegal character in host");
    }
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let (host, v6) = if let Some(v6) = host_port.strip_prefix('[') {
        (v6.split_once(']').map(|(h, _)| h).ok_or("malformed URL: unterminated IPv6 host")?, true)
    } else {
        (host_port.split_once(':').map_or(host_port, |(h, _)| h), false)
    };
    let host = host.trim_end_matches('.');
    if host.is_empty() {
        if special {
            return Err("malformed URL: no host");
        }
        return Ok(Target { scheme, host: None, idn: false, path: None });
    }
    let (host, idn) = canonical_host(host, v6)?;
    Ok(Target { scheme, host: Some(host), idn, path: None })
}

/// Zero-width and bidirectional-override characters, which make a string display differently
/// from what it is.
pub(crate) fn is_invisible(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

/// The path of a `file:` URL (the part after `file:`), percent-decoded. Only local files
/// (`file:///p`, `file://localhost/p`, `file:/p`) are accepted. On Windows the slash before a
/// drive letter goes (`file:///C:/x` is `C:/x`), so the path names a file the OS can resolve.
fn file_url(rest: &str) -> Result<Cow<'_, str>, &'static str> {
    let decoded = file_url_path(rest)?;
    if cfg!(windows) && is_drive_path(decoded.strip_prefix('/').unwrap_or("")) {
        return Ok(match decoded {
            Cow::Borrowed(p) => Cow::Borrowed(&p[1..]),
            Cow::Owned(p) => Cow::Owned(p[1..].to_string()),
        });
    }
    Ok(decoded)
}

/// `C:/...` or `C:\...` (or a bare `C:`).
fn is_drive_path(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 2
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b.len() == 2 || matches!(b[2], b'/' | b'\\'))
}

fn file_url_path(rest: &str) -> Result<Cow<'_, str>, &'static str> {
    let path = match rest.strip_prefix("//") {
        Some(after) => {
            let slash = after.find('/').unwrap_or(after.len());
            let host = &after[..slash];
            if !(host.is_empty() || host.eq_ignore_ascii_case("localhost")) {
                return Err("file URL names a remote host");
            }
            &after[slash..]
        }
        None => rest,
    };
    let path = &path[..path.find(['?', '#']).unwrap_or(path.len())];
    if path.is_empty() {
        return Err("file URL has no path");
    }
    percent_decode(path)
}

fn percent_decode(text: &str) -> Result<Cow<'_, str>, &'static str> {
    if !text.contains('%') {
        return Ok(Cow::Borrowed(text));
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3).ok_or("malformed percent escape")?;
            let hex = std::str::from_utf8(hex).map_err(|_| "malformed percent escape")?;
            out.push(u8::from_str_radix(hex, 16).map_err(|_| "malformed percent escape")?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).map_err(|_| "percent escape is not UTF-8")?;
    if decoded.chars().any(|c| c.is_control() || is_invisible(c)) {
        return Err("path contains control or invisible characters");
    }
    Ok(Cow::Owned(decoded))
}

/// Lower-case the host and put IP literals in one standard form, so `0x7f.1`, `2130706433`
/// and `127.0.0.1` are the same host, as browsers consider them. Returns whether the host is
/// internationalized.
fn canonical_host(host: &str, v6: bool) -> Result<(Cow<'_, str>, bool), &'static str> {
    if v6 {
        let addr: Ipv6Addr = host.parse().map_err(|_| "malformed URL: invalid IPv6 host")?;
        return Ok(match addr.to_ipv4_mapped() {
            Some(v4) => (Cow::Owned(v4.to_string()), false),
            None => (Cow::Owned(addr.to_string()), false),
        });
    }
    if let Some(v4) = parse_ipv4(host)? {
        return Ok((Cow::Owned(v4.to_string()), false));
    }
    let mut idn = false;
    for c in host.chars() {
        if !c.is_ascii() {
            idn = true;
        } else if !(c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_')) {
            return Err("malformed URL: illegal character in host");
        }
    }
    idn |= host.split('.').any(|label| label.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("xn--")));
    let host = if host.bytes().any(|b| b.is_ascii_uppercase()) || idn {
        Cow::Owned(host.chars().flat_map(char::to_lowercase).collect())
    } else {
        Cow::Borrowed(host)
    };
    Ok((host, idn))
}

/// WHATWG IPv4 parsing: when the last label is numeric the host is an address, written with
/// one to four parts, each decimal, octal (`0` prefix) or hex (`0x`).
fn parse_ipv4(host: &str) -> Result<Option<Ipv4Addr>, &'static str> {
    let last = host.rsplit('.').next().unwrap_or(host);
    if last.is_empty() || parse_part(last).is_none() {
        return Ok(None);
    }
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() > 4 {
        return Err("malformed URL: invalid IPv4 host");
    }
    let mut numbers = Vec::with_capacity(4);
    for part in &parts {
        numbers.push(parse_part(part).ok_or("malformed URL: invalid IPv4 host")?);
    }
    let (init, tail) = numbers.split_at(numbers.len() - 1);
    if init.iter().any(|&n| n > 255) {
        return Err("malformed URL: invalid IPv4 host");
    }
    let tail = tail[0];
    if tail >= 1u64 << (8 * (5 - numbers.len())) {
        return Err("malformed URL: invalid IPv4 host");
    }
    let mut value = tail;
    for (i, &n) in init.iter().enumerate() {
        value += n << (8 * (3 - i));
    }
    Ok(Some(Ipv4Addr::from(value as u32)))
}

fn parse_part(part: &str) -> Option<u64> {
    let (digits, radix) = if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
        (hex, 16)
    } else if part.len() > 1 && part.starts_with('0') {
        (&part[1..], 8)
    } else {
        (part, 10)
    };
    if digits.is_empty() {
        // `0x` alone is zero in WHATWG.
        return (radix == 16).then_some(0);
    }
    if digits.len() > 12 {
        return None;
    }
    u64::from_str_radix(digits, radix).ok()
}

/// The canonical form of a domain pattern from the policy, so IP literals in patterns match
/// however the URL spells them.
pub(crate) fn canonical_pattern(source: &str) -> String {
    let source = source.trim().trim_end_matches('.').to_ascii_lowercase();
    let unbracketed = source.strip_prefix('[').and_then(|s| s.strip_suffix(']'));
    match unbracketed {
        Some(v6) => canonical_host(v6, true).map_or(source.clone(), |(h, _)| h.into_owned()),
        None => match parse_ipv4(&source) {
            Ok(Some(v4)) => v4.to_string(),
            _ => source,
        },
    }
}

/// The file extension (lower-cased, without the dot) of the last path component, ignoring
/// trailing slashes (`/Applications/Terminal.app/` → `app`).
pub(crate) fn extension(path: &str) -> Option<String> {
    let name = path.trim_end_matches('/').rsplit('/').next()?;
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty() && !ext.is_empty()).then(|| ext.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(url: &str) -> Option<String> {
        split(url).unwrap().host.map(|h| h.into_owned())
    }

    #[test]
    fn ip_literals_are_canonical() {
        for spelling in [
            "http://127.0.0.1/",
            "http://2130706433/",
            "http://0x7f000001/",
            "http://0x7f.1/",
            "http://0177.0.0.1/",
            "http://127.1/",
            "http://127.0.1/",
            "http://127.0.0.1./",
            "http://[::ffff:127.0.0.1]/",
            "http://[::FFFF:7f00:1]/",
        ] {
            assert_eq!(host(spelling).as_deref(), Some("127.0.0.1"), "{spelling}");
        }
        assert_eq!(host("http://[0:0:0:0:0:0:0:1]:80/").as_deref(), Some("::1"));
        assert!(split("http://256.0.0.1/").is_err());
        assert!(split("http://1.2.3.4.5/").is_err());
        assert!(split("http://1.2.3.0x1ff/").is_err());
        assert!(split("http://[::g]/").is_err());
        // Not numeric at the end: an ordinary name.
        assert_eq!(host("http://1.2.3.com/").as_deref(), Some("1.2.3.com"));
    }

    #[test]
    fn hosts_and_schemes() {
        assert_eq!(host("HTTPS://Example.COM./x").as_deref(), Some("example.com"));
        assert_eq!(host("https://user:pw@example.com:8443/").as_deref(), Some("example.com"));
        assert!(split("https://ex%61mple.com/").is_err());
        assert!(split("https:///evil.test/").is_err());
        assert!(split("https:////evil.test/").is_err());
        assert!(split("https://").is_err());
        assert!(split("https://evil.test\u{202e}moc.elpmaxe").is_err());
        assert!(split("https://evil!.test").is_err());
        let t = split("https://pаypal.com/").unwrap();
        assert!(t.idn);
        assert!(split("https://xn--pypal-4ve.com/").unwrap().idn);
        assert!(!split("https://paypal.com/").unwrap().idn);
        let t = split("mailto:someone@example.com").unwrap();
        assert_eq!((t.scheme.as_str(), t.host), ("mailto", None));
    }

    #[test]
    fn file_targets() {
        let path = |t: &str| split(t).unwrap().path.map(|p| p.into_owned());
        assert_eq!(path("/Applications/Terminal.app").as_deref(), Some("/Applications/Terminal.app"));
        assert_eq!(path("file:///Users/x/My%20File.txt").as_deref(), Some("/Users/x/My File.txt"));
        assert_eq!(path("FILE://localhost/tmp/a.command").as_deref(), Some("/tmp/a.command"));
        assert_eq!(path("file:/tmp/a").as_deref(), Some("/tmp/a"));
        assert!(split("file://server/share/x").is_err());
        let drive = path("file:///C:/Users/x/a%2Ecommand");
        if cfg!(windows) {
            assert_eq!(drive.as_deref(), Some("C:/Users/x/a.command"));
        } else {
            assert_eq!(drive.as_deref(), Some("/C:/Users/x/a.command"));
        }
        assert!(is_drive_path("C:/x") && is_drive_path("c:\\x") && is_drive_path("D:"));
        assert!(!is_drive_path("C:x") && !is_drive_path("/C:/x") && !is_drive_path("1:/x"));
        // `file://C:/x` puts the drive where the host goes; refused rather than guessed.
        assert!(split("file://C:/x").is_err());
        assert!(split("file:///tmp/a%0a.txt").is_err());
        assert!(split("file:///tmp/a%zz").is_err());
        assert_eq!(extension("/Applications/Terminal.app/").as_deref(), Some("app"));
        assert_eq!(extension("/tmp/run.COMMAND").as_deref(), Some("command"));
        assert_eq!(extension("/tmp/.profile"), None);
        assert_eq!(extension("/tmp/script"), None);
        assert_eq!(canonical_pattern("0x7f.1"), "127.0.0.1");
        assert_eq!(canonical_pattern("[::1]"), "::1");
        assert_eq!(canonical_pattern("Example.com."), "example.com");
    }
}
