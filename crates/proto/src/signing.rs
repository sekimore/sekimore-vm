//! The stream of signatures: sekimore-gw in the gw VM asks, the host answers with the person's
//! ssh-agent behind a filter.
//!
//! The host opens it over the gw VM's control port, like a session ([`crate::enter`]), with a kind
//! of its own and no body. The guest agent answers with [`ToHost::Started`] once sekimore-gw has
//! taken it, or with [`ToHost::Failed`]. From then on the gateway sends messages of the ssh-agent
//! protocol, `u32 len | bytes`, and gets one answer to each before it sends the next. The gateway
//! cannot open it: while there is none, it has no way to ask. When the host closes it, the gateway
//! reads the end and closes its side.
//!
//! [`KIND_API`] is opened the same way and is a connection to sekimore-gw's own API: HTTP from the
//! first byte on. Requests whose answers go on while they are made need it, and those with a secret,
//! which must not stand in a command.

use std::io::{Read, Write};

use crate::enter::{EnterError, ToHost, MAGIC, PROTOCOL};

pub const KIND_SIGNING: u8 = 2;
pub const KIND_API: u8 = 3;
/// What follows [`MAGIC`] in every start: the protocol, the kind, the length of the body.
pub const HEADER: usize = 9;

fn header(kind: u8) -> [u8; HEADER] {
    let mut h = [0; HEADER];
    h[..4].copy_from_slice(&PROTOCOL.to_be_bytes());
    h[4] = kind;
    h
}

/// The kind of stream that is asked for by what followed [`MAGIC`], if it is one of these.
pub fn asked(h: &[u8; HEADER]) -> Option<u8> {
    [KIND_SIGNING, KIND_API]
        .into_iter()
        .find(|k| *h == header(*k))
}

/// The host's side: asks for the stream on a new connection. `Ok(Err)` is the guest's refusal, text
/// from the guest.
pub fn start<S: Read + Write>(s: &mut S, kind: u8) -> Result<Result<(), String>, EnterError> {
    s.write_all(&[&MAGIC[..], &header(kind)].concat())?;
    match ToHost::read(s)? {
        Some(ToHost::Started) => Ok(Ok(())),
        Some(ToHost::Failed(m)) => Ok(Err(m)),
        // a control channel without the guest agent takes the request for a command
        Some(_) => Ok(Err("the VM's image is too old for this".into())),
        None => Ok(Err("the VM closed the connection".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enter::{Start, Work, Zone};

    #[test]
    fn a_session_is_not_taken_for_this_stream() {
        let session = Start {
            work: Work::Exec,
            zone: Zone::Sandbox,
            root: false,
            tty: None,
            argv: vec![],
        };
        let b = session.encode().unwrap();
        assert_eq!(asked(b[4..4 + HEADER].try_into().unwrap()), None);
        for kind in [KIND_SIGNING, KIND_API] {
            assert_eq!(asked(&header(kind)), Some(kind));
            let mut longer = header(kind);
            longer[8] = 1;
            assert_eq!(asked(&longer), None);
        }
    }
}
