//! For the tests that start a simulator on real sockets.

#[path = "../../../tyr/tests/common/ports.rs"]
mod ports;

/// Free ports that no other test gets, and that the OS does not hand to a socket which asks for
/// any port, as the clients of the tests that run at the same time do.
pub(crate) fn free_ports<const N: usize>() -> [u16; N] {
    core::array::from_fn(|_| ports::free_port())
}
