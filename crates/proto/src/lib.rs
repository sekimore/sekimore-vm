//! Wire formats of sekimore-vm, ported from spike/win-cable (its Go code is the specification):
//!
//! - [`frame`]: the cable's framing between a guest's forwarder and the host relay
//! - [`ctl`]: the control channel, the host running a command in a guest over vsock
//!
//! Both are generic over [`std::io::Read`] and [`std::io::Write`]; the sockets are the caller's.

pub mod ctl;
pub mod frame;
