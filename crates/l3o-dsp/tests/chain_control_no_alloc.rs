//! Chain control operations (reorder, bypass, reset) must not allocate —
//! measured in a dedicated test binary so parallel unit tests cannot
//! pollute the counting allocator.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use l3o_dsp::{Chain, Processor};

static ALLOCS: AtomicUsize = AtomicUsize::new(0);

struct Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        // Safety: forwarded unchanged to the system allocator.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // Safety: forwarded unchanged to the system allocator.
        unsafe { System.dealloc(ptr, layout) };
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

#[test]
fn chain_control_operations_do_not_allocate() {
    let specs = vec![
        l3o_core::EffectSpec::Gain { gain_db: -12.0 },
        l3o_core::EffectSpec::Width { width: 0.0 },
    ];
    let mut chain = Chain::new(&specs).unwrap();
    chain.prepare(48_000, 128);
    chain.reset();
    assert_eq!(chain.order(), &[0, 1]);

    // Warmup outside the measured window: build, prepare, one process pass.
    let mut block = vec![0.5f32; 256];
    chain.process(&mut l3o_dsp::AudioBlock::new(&mut block, 2, 48_000));

    let before = ALLOCS.load(Ordering::Relaxed);
    chain.reorder(&[1, 0]).unwrap();
    chain.set_bypassed(true);
    chain.set_bypassed(false);
    chain.set_effect_bypassed(0, true).unwrap();
    chain.set_effect_bypassed(0, false).unwrap();
    chain.reset();
    chain.reorder(&[0, 1]).unwrap();
    chain.process(&mut l3o_dsp::AudioBlock::new(&mut block, 2, 48_000));
    let after = ALLOCS.load(Ordering::Relaxed);

    assert_eq!(before, after, "chain control operations allocated");
    assert_eq!(chain.order(), &[0, 1]);
}
