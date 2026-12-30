//! Wire formats of sekimore-vm, ported from spike/win-cable (its Go code is the specification):
//!
//! - [`frame`]: the cable's framing between a guest's forwarder and the host relay
//! - [`ctl`]: the control channel, the host running a command in a guest over vsock
//! - [`enter`]: a command or a shell in a container of the zone VM, on the same port as [`ctl`]
//! - [`files`]: the files and variables a zone's container gets, on that port too
//! - [`signing`]: signatures of git from the person's ssh-agent, for the gateway in the gw VM
//!
//! All are generic over [`std::io::Read`] and [`std::io::Write`]; the sockets are the caller's.

pub mod ctl;
pub mod enter;
pub mod files;
pub mod frame;
pub mod signing;
