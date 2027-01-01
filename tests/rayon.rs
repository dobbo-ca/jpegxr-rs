//! Decodes called from rayon tasks. The pipeline waits on a rayon scope, and a rayon worker that
//! waits runs other jobs of its own pool meanwhile: such a call must not use the pipeline, or the
//! next tile decodes inside this one (without bound: stack overflow) or a job that needs the same
//! decoder deadlocks it.

use jpegxr::{Decoder, Limits, Scratch, ThreadPool};
use rayon::prelude::*;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

/// A flat 256 x 256 (pipeline sized) 8bppGray, DC-only, one-tile JPEG XR file.
fn gray8() -> Vec<u8> {
    let mut v = b"II\xbc\x01\x08\0\0\0\x02\0".to_vec();
    for (tag, count, value) in [(0xbc01u16, 16u32, 38u32), (0xbcc0, 1, 54)] {
        v.extend(tag.to_le_bytes());
        v.extend(4u16.to_le_bytes());
        v.extend(count.to_le_bytes());
        v.extend(value.to_le_bytes());
    }
    v.extend([0; 4]);
    v.extend(b"\x24\xc3\xdd\x6f\x03\x4e\xfe\x4b\xb1\x85\x3d\x77\x76\x8d\xc9\x08");
    v.extend(b"WMPHOTO\0\x11\x00\x00\x01");
    v.extend(255u32.to_be_bytes());
    v.extend(255u32.to_be_bytes());
    v.extend([0x03, 0x80, 0x80, 0, 0, 0, 0, 1, 0]);
    v
}

const TWO: fn() -> Limits = || Limits {
    max_threads: 2,
    ..Limits::default()
};

/// A busy one-thread pool under many callers: no decode may start inside another's frame.
#[test]
fn decodes_in_a_par_iter_do_not_nest() {
    thread_local!(static DEPTH: Cell<usize> = const { Cell::new(0) });
    let (tile, go) = (gray8(), AtomicBool::new(false));
    let pool = ThreadPool::new(1).unwrap();
    let deepest = AtomicUsize::new(0);
    (0..2_000).into_par_iter().for_each(|_| {
        let depth = DEPTH.get() + 1;
        DEPTH.set(depth);
        deepest.fetch_max(depth, Relaxed);
        // Fail before the stack does.
        assert!(depth < 8, "decodes nest {depth} deep");
        let mut dst = vec![0; 256 * 256];
        let d = Decoder::with_pool(&tile, &TWO(), &pool).unwrap();
        d.decode_into(&mut dst, 256, &go).unwrap();
        DEPTH.set(depth - 1);
    });
    assert_eq!(deepest.load(Relaxed), 1);
}

/// `decode_into` on one shared reusing decoder from both sides of a `join`.
#[test]
fn a_shared_reusing_decoder_does_not_deadlock_under_join() {
    let (tile, go) = (gray8(), AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut scratch = Scratch::default();
        let d = Decoder::reusing(&tile, &TWO(), None, &mut scratch).unwrap();
        let one = || d.decode_into(&mut vec![0; 256 * 256], 256, &go).unwrap();
        let rp = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        rp.install(|| {
            for _ in 0..2_000 {
                rayon::join(one, one);
            }
        });
        tx.send(()).unwrap();
    });
    rx.recv_timeout(std::time::Duration::from_secs(60))
        .expect("deadlock");
}
