//! Giving freed memory back to the system.

/// glibc keeps the pages of freed allocations (video frames, decoded images, a
/// closed player's buffers) in the process until told otherwise. Call after
/// releasing a lot; the work runs off the UI thread, coalesced to one trim per
/// couple of seconds however often it is asked for.
pub fn trim_soon() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        use std::sync::atomic::{AtomicBool, Ordering};
        static PENDING: AtomicBool = AtomicBool::new(false);
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> i32;
        }
        if PENDING.swap(true, Ordering::AcqRel) {
            return;
        }
        std::thread::spawn(|| {
            // let the frees that asked for it (and those right behind them) land first
            std::thread::sleep(std::time::Duration::from_secs(2));
            PENDING.store(false, Ordering::Release);
            // SAFETY: plain glibc call, no pointers involved
            unsafe { malloc_trim(0) };
        });
    }
}

/// Drops `v` (an mpv engine: its teardown joins threads) on its own thread, then trims.
pub fn drop_off_thread<T: Send + 'static>(v: T) {
    std::thread::spawn(move || {
        drop(v);
        trim_soon();
    });
}
