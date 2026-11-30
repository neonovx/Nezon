//! Unified memory (the linux-hwrt fork's `--xmem`, a patched Linux driver
//! that maps title memory for the card itself). Not on Windows hosts: the
//! fork's code that asks about it is ported with this stand-in, which says
//! no memory is unified.

/// Whether `[at, at + len)` is unified memory: never here.
pub(crate) fn covers(_at: u64, _len: u64) -> bool {
    false
}