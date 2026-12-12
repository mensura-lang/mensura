//! A work meter for the test build: the number of per-element lambda
//! applications and key comparisons an evaluation performs, so a test can
//! pin an operation's cost by size rather than by wall time.  Outside tests
//! `tick` compiles to nothing.

#[cfg(test)]
thread_local! {
    static WORK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Count `n` units of work: one lambda body evaluated for one element, or
/// one comparison of two keys.
#[inline]
pub(super) fn tick(n: u64) {
    #[cfg(test)]
    WORK.with(|w| w.set(w.get() + n));
    #[cfg(not(test))]
    let _ = n;
}

/// The work counted on this thread since the last call, resetting it.
#[cfg(test)]
pub(super) fn take() -> u64 {
    WORK.with(|w| w.replace(0))
}
