//! The sekimore-vm daemon: owns the VMs and the relays, answers the REST API on a per-user
//! AF_UNIX socket. See [`config`] for where it keeps things and [`runtime`] for what `up`,
//! `status` and `down` do.

pub mod bundle;
pub mod config;
pub mod credentials;
pub mod daemon;
pub mod enter;
pub mod folders;
pub mod gwconf;
pub mod handlers;
pub mod host;
pub mod hostconfig;
pub mod http;
pub mod images;
pub mod relay;
pub mod runtime;
pub mod saves;
pub mod secrets;
mod settings;
pub mod signing;
pub mod sizes;
pub mod sock;
pub mod state;
pub mod sys;
pub mod term;
pub mod vms;
pub mod zoneimage;
