//! The per-step hot path: turn a captured Retina frame into the base64 PNG a model receives,
//! plus the pieces around it (coordinate mapping, tool-call translation, settle comparison).
//!
//! `cargo bench -p cu-agent`

use criterion::{black_box, criterion_group, criterion_main, Criterion};
use cu_agent::anthropic::ToolUse;
use cu_agent::image::{changed_fraction, downscale, EncodedImage};
use cu_agent::{
    CoordMap, Executor, ExecutorConfig, ImageSize, InputTuning, KeyOptions, PngEncoder, ScalePolicy, Settle,
};
use cu_core::mock::MockComputer;

fn pipeline(c: &mut Criterion) {
    let bounds = MockComputer::DISPLAY;
    let frame = MockComputer::test_pattern(2560, 1600, bounds);
    let target =
        ScalePolicy::anthropic_high_res().target_for(ImageSize::new(frame.width, frame.height), bounds);
    let rgb = downscale(&frame, target);

    c.bench_function("downscale 2560x1600 -> 1280x800", |b| b.iter(|| downscale(black_box(&frame), target)));
    for level in [1u8, 3, 6] {
        c.bench_function(&format!("png+base64 1280x800 level {level}"), |b| {
            b.iter(|| EncodedImage::encode(black_box(&rgb), &PngEncoder { level }).unwrap())
        });
    }
    c.bench_function("changed_fraction 2560x1600 (48x48 samples)", |b| {
        b.iter(|| changed_fraction(black_box(&frame), black_box(&frame), 48))
    });
    c.bench_function("scale policy fit 5120x2880", |b| {
        b.iter(|| ScalePolicy::anthropic_standard().fit(black_box(5120), black_box(2880)))
    });

    let map = CoordMap::pixels(bounds, target);
    c.bench_function("coord round trip", |b| {
        b.iter(|| map.to_model(map.to_point(black_box(512.0), black_box(742.0))))
    });

    let call: ToolUse = serde_json::from_str(
        r#"{"type":"tool_use","id":"toolu_1","name":"left_click","toolset_name":"computer","input":{"coordinate":[512,742],"text":"shift"}}"#,
    )
    .unwrap();
    c.bench_function("parse+translate left_click", |b| {
        b.iter(|| {
            let action = black_box(&call).computer_action().unwrap().unwrap();
            action.translate(&map, &InputTuning::default(), KeyOptions::default()).unwrap()
        })
    });

    let mock = MockComputer::new();
    let config = ExecutorConfig { settle: Settle::None, ..ExecutorConfig::default() };
    let mut executor = Executor::new(mock.backend(), config);
    c.bench_function("observe (capture mock + downscale + png + base64)", |b| {
        b.iter(|| executor.observe().unwrap())
    });
    c.bench_function("execute left_click over mock", |b| {
        b.iter(|| executor.execute_anthropic(black_box(&call)))
    });
}

criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(20);
    targets = pipeline
}
criterion_main!(benches);
