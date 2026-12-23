//! Panics from a file whose path holds "rqrr", as those of rqrr itself do.

pub fn known_assert() {
    panic!("assertion failed: scan >= 1");
}

pub fn another() {
    panic!("something else");
}
