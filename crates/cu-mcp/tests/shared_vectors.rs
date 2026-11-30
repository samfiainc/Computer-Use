//! Behaviour cu-mcp shares with cu-agent: key names, scroll units of the `computer` tool,
//! coordinate mapping of downscaled screenshots, base64 and screenshot encoding. The vectors
//! are cu-agent's `tests/fixtures/shared/vectors.json`, read by relative path so both crates
//! test against the same file.

mod common;

use common::{quiet, Client};
use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{CaptureOptions, KeyChord, Point, Rect, ScreenCapture};
use cu_mcp::{Config, DefaultEncoder, EncodeOptions, ImageEncoder, ImageFormat, ToolProfile};
use serde_json::{json, Value};

fn vectors() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../cu-agent/tests/fixtures/shared/vectors.json");
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    serde_json::from_str(&text).unwrap()
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap()
}

fn rect(v: &Value) -> Rect {
    Rect::new(f(&v[0]), f(&v[1]), f(&v[2]), f(&v[3]))
}

fn both() -> Client {
    Client::with_config(Config { profile: ToolProfile::Both, ..quiet() })
}

#[test]
fn key_names() {
    let mut c = both();
    for case in vectors()["keys"].as_array().unwrap() {
        let input = case["input"].as_str().unwrap();
        if cfg!(windows) && case.get("windows").is_some() {
            continue; // means something else on Windows; see cu_mcp's keys tests
        }
        // The granular tool and the Anthropic-shaped one parse keys the same way.
        for (tool, args) in
            [("press_key", json!({ "key": input })), ("computer", json!({ "action": "key", "text": input }))]
        {
            c.mock.take_events();
            if case["error"] == true {
                c.tool_error(tool, args);
                assert_eq!(c.mock.take_events(), [], "{tool} {input}");
                continue;
            }
            let want: KeyChord = case["chord"].as_str().unwrap().parse().unwrap();
            c.ok(tool, args);
            assert_eq!(
                c.mock.take_events(),
                [
                    InputEvent::KeyDown { key: want.key, modifiers: want.modifiers },
                    InputEvent::KeyUp { key: want.key, modifiers: want.modifiers }
                ],
                "{tool} {input}"
            );
        }
    }
}

#[test]
fn scroll_units() {
    let mut c = both();
    for case in vectors()["scroll"]["cases"].as_array().unwrap() {
        c.mock.take_events();
        c.ok(
            "computer",
            json!({ "action": "scroll", "coordinate": [100, 100], "scroll_direction": case["direction"], "scroll_amount": case["amount"] }),
        );
        let scroll = c.mock.take_events().into_iter().find_map(|e| match e {
            InputEvent::Scroll { dx, dy, .. } => Some((dx, dy)),
            _ => None,
        });
        assert_eq!(scroll, Some((f(&case["dx"]), f(&case["dy"]))), "{case}");
    }
}

#[test]
fn coordinates() {
    for case in vectors()["coordinates"].as_array().unwrap() {
        // A screenshot of exactly `image` pixels covering `bounds` sets the mapping.
        let (w, h) = (case["image"][0].as_u64().unwrap() as u32, case["image"][1].as_u64().unwrap() as u32);
        let mock = MockComputer::new();
        mock.set_frame(MockComputer::test_pattern(w, h, rect(&case["bounds"])));
        let mut c = Client::with_mock(mock, quiet());
        let shot = c.ok("screenshot", json!({ "max_dimension": w.max(h), "format": "png" }));
        assert_eq!(
            (shot["structuredContent"]["width"].as_u64(), shot["structuredContent"]["height"].as_u64()),
            (Some(u64::from(w)), Some(u64::from(h)))
        );
        c.mock.take_events();
        let args = json!({ "x": case["px"][0], "y": case["px"][1] });
        if case["error"] == true {
            assert!(c.tool_error("click", args).contains("outside"), "{case}");
            assert_eq!(c.mock.events(), []);
            continue;
        }
        c.ok("click", args);
        let Some(InputEvent::MouseMove(p)) = c.mock.events().first().cloned() else { panic!("{case}") };
        let want = Point::new(f(&case["point"][0]), f(&case["point"][1]));
        let tolerance = f(&case["tolerance"]) + 1e-9;
        assert!((p.x - want.x).abs() <= tolerance && (p.y - want.y).abs() <= tolerance, "{case}: got {p:?}");
        assert!(rect(&case["bounds"]).contains(p), "{case}: {p:?} is outside the image");
    }
}

#[test]
fn base64() {
    for case in vectors()["base64"].as_array().unwrap() {
        let bytes: Vec<u8> = match (case["text"].as_str(), case["hex"].as_str()) {
            (Some(text), _) => text.as_bytes().to_vec(),
            (None, Some(hex)) => {
                (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect()
            }
            _ => panic!("{case}"),
        };
        let encoded = cu_mcp::base64::encode(&bytes);
        assert_eq!(encoded, case["base64"].as_str().unwrap(), "{case}");
        assert_eq!(cu_mcp::base64::decode(&encoded).unwrap(), bytes, "{case}");
    }
}

#[test]
fn screenshot_encoding() {
    let v = vectors()["encode"].clone();
    let frame = MockComputer::new().capture(&CaptureOptions::default()).unwrap();
    assert_eq!(frame.bounds, rect(&v["frame"]["bounds"]));
    assert_eq!(u64::from(frame.width), v["frame"]["pixels"][0].as_u64().unwrap());
    // The server's default screenshot size.
    let max = Config::default().max_dimension;
    let options = EncodeOptions { format: ImageFormat::Png, quality: 80, max_width: max, max_height: max };
    let image = DefaultEncoder.encode(&frame, &options).unwrap();
    assert_eq!((f64::from(image.width), f64::from(image.height)), (f(&v["size"][0]), f(&v["size"][1])));
    let decoder = png::Decoder::new(std::io::Cursor::new(image.data));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    for p in v["pixels"].as_array().unwrap() {
        let (x, y) = (p["at"][0].as_u64().unwrap() as usize, p["at"][1].as_u64().unwrap() as usize);
        let i = (y * info.width as usize + x) * 3;
        let want: Vec<u8> = p["rgb"].as_array().unwrap().iter().map(|c| c.as_u64().unwrap() as u8).collect();
        assert_eq!(&buf[i..i + 3], &want[..], "{p}");
    }
}
