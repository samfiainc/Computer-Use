//! Behaviour cu-agent shares with cu-mcp: key names, scroll units, coordinate mapping of
//! downscaled screenshots, base64 and screenshot encoding. The vectors live in
//! `tests/fixtures/shared/vectors.json`; `crates/cu-mcp/tests/shared_vectors.rs` reads the same
//! file, so a divergence between the two crates fails one of them.

mod common;

use common::*;
use cu_agent::image::{base64_encode, downscale};
use cu_agent::keys::{parse_combo, KeyOptions};
use cu_agent::{anthropic, CoordMap, EncodedImage, ImageSize, PngEncoder, ScalePolicy};
use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{KeyChord, Point, Rect};
use serde_json::{json, Value};

fn vectors() -> Value {
    fixture("shared/vectors.json")
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap()
}

fn rect(v: &Value) -> Rect {
    Rect::new(f(&v[0]), f(&v[1]), f(&v[2]), f(&v[3]))
}

/// Run one Anthropic toolset member against a fresh executor on `mock`; return the events.
fn member(mock: &MockComputer, name: &str, input: Value) -> (bool, Vec<InputEvent>) {
    reset(mock);
    let call: anthropic::ToolUse = serde_json::from_value(
        json!({"type": "tool_use", "id": "t", "name": name, "toolset_name": "computer", "input": input}),
    )
    .unwrap();
    let out = executor_on(mock, quiet_config()).0.execute_anthropic(&call);
    (out.is_error(), mock.take_events())
}

#[test]
fn key_names() {
    let mock = MockComputer::new();
    mock.set_frame(MockComputer::test_pattern(1280, 800, MockComputer::DISPLAY));
    for case in vectors()["keys"].as_array().unwrap() {
        let input = case["input"].as_str().unwrap();
        if cfg!(windows) && case.get("windows").is_some() {
            continue; // means something else on Windows; see cu_agent::keys' own tests
        }
        let chord = parse_combo(input, KeyOptions::default()).ok().and_then(|c| c.chord());
        if case["error"] == true {
            assert!(chord.is_none(), "{input}: expected no single chord, got {chord:?}");
            continue;
        }
        let want: KeyChord = case["chord"].as_str().unwrap().parse().unwrap();
        assert_eq!(chord, Some(want), "{input}");
        // End to end through the Anthropic `key` action.
        let (failed, events) = member(&mock, "key", json!({"text": input}));
        assert!(!failed, "{input}");
        assert_eq!(
            events,
            [
                InputEvent::KeyDown { key: want.key, modifiers: want.modifiers },
                InputEvent::KeyUp { key: want.key, modifiers: want.modifiers }
            ],
            "{input}"
        );
    }
}

#[test]
fn scroll_units() {
    let mock = MockComputer::new();
    mock.set_frame(MockComputer::test_pattern(1280, 800, MockComputer::DISPLAY));
    for case in vectors()["scroll"]["cases"].as_array().unwrap() {
        let input = json!({"coordinate": [100, 100], "scroll_direction": case["direction"], "scroll_amount": case["amount"]});
        let (failed, events) = member(&mock, "scroll", input);
        assert!(!failed, "{case}");
        let scroll = events.iter().find_map(|e| match e {
            InputEvent::Scroll { dx, dy, .. } => Some((*dx, *dy)),
            _ => None,
        });
        assert_eq!(scroll, Some((f(&case["dx"]), f(&case["dy"]))), "{case}");
    }
}

#[test]
fn coordinates() {
    for case in vectors()["coordinates"].as_array().unwrap() {
        let image = &case["image"];
        let map = CoordMap::pixels(
            rect(&case["bounds"]),
            ImageSize::new(image[0].as_u64().unwrap() as u32, image[1].as_u64().unwrap() as u32),
        );
        let (x, y) = (f(&case["px"][0]), f(&case["px"][1]));
        if case["error"] == true {
            assert!(!map.in_range(x, y), "{case}");
            continue;
        }
        assert!(map.in_range(x, y), "{case}");
        let p = map.to_point(x, y);
        let want = Point::new(f(&case["point"][0]), f(&case["point"][1]));
        let tolerance = f(&case["tolerance"]) + 1e-9;
        assert!((p.x - want.x).abs() <= tolerance && (p.y - want.y).abs() <= tolerance, "{case}: got {p:?}");
        assert!(map.bounds.contains(p), "{case}: {p:?} is outside the image");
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
        assert_eq!(base64_encode(&bytes), case["base64"].as_str().unwrap(), "{case}");
    }
}

#[test]
fn screenshot_encoding() {
    let v = vectors()["encode"].clone();
    let frame =
        cu_core::ScreenCapture::capture(&MockComputer::new(), &cu_core::CaptureOptions::default()).unwrap();
    assert_eq!((frame.width, frame.height), (v["frame"]["pixels"][0].as_u64().unwrap() as u32, 1600));
    assert_eq!(frame.bounds, rect(&v["frame"]["bounds"]));
    let size =
        ScalePolicy::anthropic_high_res().target_for(ImageSize::new(frame.width, frame.height), frame.bounds);
    assert_eq!(size, ImageSize::new(f(&v["size"][0]) as u32, f(&v["size"][1]) as u32));
    let rgb = downscale(&frame, size);
    let encoded = EncodedImage::encode(&rgb, &PngEncoder::default()).unwrap();
    let png = decode_base64(&encoded.base64);
    let decoder = png::Decoder::new(std::io::Cursor::new(png));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!((info.width, info.height), (size.width, size.height));
    for p in v["pixels"].as_array().unwrap() {
        let (x, y) = (p["at"][0].as_u64().unwrap() as usize, p["at"][1].as_u64().unwrap() as usize);
        let i = (y * info.width as usize + x) * 3;
        let want: Vec<u8> = p["rgb"].as_array().unwrap().iter().map(|c| c.as_u64().unwrap() as u8).collect();
        assert_eq!(&buf[i..i + 3], &want[..], "{p}");
    }
}

fn decode_base64(text: &str) -> Vec<u8> {
    let value = |c: u8| match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => panic!("bad base64 byte {c}"),
    };
    let mut out = Vec::new();
    for chunk in text.trim_end_matches('=').as_bytes().chunks(4) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, c)| n | u32::from(value(*c)) << (18 - 6 * i));
        out.extend_from_slice(&n.to_be_bytes()[1..chunk.len()]);
    }
    out
}
