//! Opaque-cursor pagination for list results.
//!
//! A cursor encodes the offset of the next item and the length of the list it was issued for,
//! so a cursor from a differently configured server (or a made-up one) is rejected with
//! `-32602` instead of silently returning the wrong page.

use serde_json::Value;

use crate::jsonrpc::RpcError;

fn encode(offset: usize, total: usize) -> String {
    crate::base64::encode(format!("cu1:{offset}:{total}").as_bytes())
}

fn decode(cursor: &str) -> Option<(usize, usize)> {
    let bytes = crate::base64::decode(cursor)?;
    let text = String::from_utf8(bytes).ok()?;
    let (offset, total) = text.strip_prefix("cu1:")?.split_once(':')?;
    Some((offset.parse().ok()?, total.parse().ok()?))
}

/// Cut `items` down to the page `cursor` names. Returns the page and the cursor of the next one.
/// Without a page size everything is one page, and any cursor is invalid.
pub fn page(
    mut items: Vec<Value>,
    cursor: Option<&Value>,
    page_size: Option<u32>,
) -> Result<(Vec<Value>, Option<String>), RpcError> {
    let invalid = || RpcError::invalid_params("Invalid cursor");
    let offset = match cursor {
        None | Some(Value::Null) => 0,
        Some(Value::String(c)) => {
            let (offset, total) = decode(c).ok_or_else(invalid)?;
            if page_size.is_none() || total != items.len() || offset == 0 || offset >= items.len() {
                return Err(invalid());
            }
            offset
        }
        Some(_) => return Err(invalid()),
    };
    let Some(size) = page_size.map(|s| s.max(1) as usize) else { return Ok((items, None)) };
    let total = items.len();
    let end = (offset + size).min(total);
    let next = (end < total).then(|| encode(end, total));
    items.truncate(end);
    items.drain(..offset);
    Ok((items, next))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pages_and_rejects_bad_cursors() {
        let items = || (0..5).map(|i| json!(i)).collect::<Vec<_>>();
        assert_eq!(page(items(), None, None).unwrap(), (items(), None));
        let (first, next) = page(items(), None, Some(2)).unwrap();
        assert_eq!(first, [json!(0), json!(1)]);
        let (second, next) = page(items(), Some(&json!(next.unwrap())), Some(2)).unwrap();
        assert_eq!(second, [json!(2), json!(3)]);
        let (third, next) = page(items(), Some(&json!(next.unwrap())), Some(2)).unwrap();
        assert_eq!((third, next), (vec![json!(4)], None));
        for bad in [
            json!("nope"),
            json!(""),
            json!(3),
            json!(encode(9, 5)),
            json!(encode(2, 4)),
            json!(encode(0, 5)),
        ] {
            assert_eq!(
                page(items(), Some(&bad), Some(2)).unwrap_err().code,
                crate::jsonrpc::INVALID_PARAMS,
                "{bad}"
            );
        }
        // A cursor is meaningless when the server does not paginate.
        assert!(page(items(), Some(&json!(encode(2, 5))), None).is_err());
    }
}
