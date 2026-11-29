//! The `cu-image` codecs behind the `image-codecs` feature.
#![cfg(feature = "image-codecs")]

mod common;

use std::sync::Arc;

use cu_core::{mock::MockComputer, Frame, PixelFormat, Rect};
use cu_record::{
    Codecs, FrameEncoder, Header, ImageEncoder, RecordError, Sink, Trajectory, TrajectoryWriter,
    WriterOptions,
};

fn frames() -> Vec<Frame> {
    let a = MockComputer::test_pattern(200, 130, MockComputer::DISPLAY);
    // The same pixels read as RGBA, a padded stride, non-opaque alpha, and a small change.
    let rgba = Frame { format: PixelFormat::Rgba8, ..a.clone() };
    let mut padded = vec![7u8; 212 * 4 * 130];
    for y in 0..130 {
        padded[y * 848..y * 848 + 800].copy_from_slice(a.row(y as u32));
    }
    padded.iter_mut().skip(3).step_by(4).for_each(|alpha| *alpha = alpha.wrapping_mul(3));
    let padded = Frame::new(200, 130, 848, PixelFormat::Bgra8, Rect::default(), padded);
    let mut changed = a.data.to_vec();
    changed[4000..4040].fill(9);
    let changed = Frame::new(200, 130, 800, a.format, a.bounds, changed);
    vec![a, rgba, padded, changed]
}

fn tight(f: &Frame) -> Vec<u8> {
    (0..f.height).flat_map(|y| f.row(y).to_vec()).collect()
}

#[test]
fn image_codecs_round_trip_exactly_through_every_layout() {
    let dir = common::scratch("image-codecs");
    for codec in [
        ImageEncoder::png(),
        ImageEncoder::qoi(),
        ImageEncoder::webp(),
        ImageEncoder::png().single_threaded(),
    ] {
        let mut codecs = Codecs::default();
        codecs.register(Arc::new(codec));
        for (i, delta) in [None, Some(Default::default())].into_iter().enumerate() {
            let path = dir.join(format!("{}-{i}", codec.name()));
            let opts = WriterOptions { encoder: Arc::new(codec), delta, encode_threads: 2 };
            let mut w =
                TrajectoryWriter::with_options(&Sink::Dir(path.clone()), Header::new(""), opts).unwrap();
            let refs: Vec<_> = frames().iter().map(|f| w.add_frame(f, true).unwrap()).collect();
            let events: Vec<_> = refs
                .iter()
                .map(|r| {
                    cu_record::EventKind::Frame(cu_record::FrameObservation {
                        frame: r.clone(),
                        reason: cu_record::FrameReason::Manual,
                        call: None,
                    })
                })
                .collect();
            for (t, e) in events.into_iter().enumerate() {
                w.push(t as u64, e).unwrap();
            }
            w.finish(9).unwrap();
            let t = Trajectory::open_with(&path, codecs.clone()).unwrap();
            assert_eq!(t.header.encoder, codec.name());
            for (f, r) in frames().iter().zip(&refs) {
                let back = t.frame(r).unwrap();
                assert_eq!(back.format, f.format);
                assert_eq!(&back.data[..], &tight(f)[..], "{} delta={}", codec.name(), delta.is_some());
            }
            // Without the codec registered the frames are unreadable, not misread.
            let plain = Trajectory::open(&path).unwrap();
            assert!(matches!(plain.frame(&refs[0]), Err(RecordError::UnknownCodec(_))));
        }
    }
    // PNG blobs in a directory trajectory are ordinary PNG files in true colour.
    let png = std::fs::read_dir(dir.join("png-0/frames")).unwrap().next().unwrap().unwrap().path();
    assert_eq!(png.extension().unwrap(), "png");
    let decoded = cu_image::decode::decode(&std::fs::read(&png).unwrap()).unwrap();
    assert_eq!((decoded.width, decoded.height), (200, 130));
}

#[test]
fn image_codecs_report_dimensions_and_reject_garbage() {
    let f = &frames()[0];
    for codec in [ImageEncoder::png(), ImageEncoder::qoi()] {
        let mut blob = Vec::new();
        codec.encode(f, &mut blob).unwrap();
        assert_eq!(codec.dimensions(&blob), Some((200, 130)));
        assert_eq!(codec.dimensions(&blob[..10]), None);
        assert!(codec.decode(&blob[..blob.len() / 2]).is_err());
        assert!(codec.decode(b"not an image").is_err());
        let mut codecs = Codecs::default();
        codecs.register(Arc::new(codec));
        codecs.set_max_pixels(1000);
        assert!(codecs.decode_checked(codec.name(), &blob, None, f.format).is_err());
    }
}
