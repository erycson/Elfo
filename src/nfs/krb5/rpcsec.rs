//! `RPCSEC_GSS` (RFC 2203): calls signed or sealed with a context of each user, which is opened
//! with that user's ticket.

use super::gss;
use super::{Client, Ticket};
use crate::nfs::xdr::{Cred, In, Out, Rpc};
use crate::sys::errno::{EACCES, EIO};
use std::collections::BTreeMap;
use std::sync::Arc;

const FLAVOR: u32 = 6;

const DATA: u32 = 0;
const INIT: u32 = 1;
const CONTINUE_INIT: u32 = 2;

pub const NONE: u32 = 1;
pub const INTEGRITY: u32 = 2;
pub const PRIVACY: u32 = 3;

/// The server does not know the context, or no longer takes it.
const CREDPROBLEM: u32 = 13;
const CTXPROBLEM: u32 = 14;

struct Context {
    gss: gss::Context,
    handle: Vec<u8>,
    /// The number of the last request.
    number: u32,
    /// When the ticket ends.
    end: i64,
}

/// The security of one connection to an NFS server.
pub struct Security {
    client: Arc<Client>,
    service: u32,
    /// By user.
    contexts: BTreeMap<u32, Context>,
}

/// The header of a call up to the verifier, without the record mark.
fn header(xid: u32, to: (u32, u32, u32), credential: &[u8]) -> Out {
    let mut m = Out::default();
    // The mark is filled in by the sender.
    m.u32(0).u32(xid).u32(0).u32(2);
    m.u32(to.0).u32(to.1).u32(to.2);
    m.u32(FLAVOR).bytes(credential);
    m
}

fn credential(kind: u32, number: u32, service: u32, handle: &[u8]) -> Vec<u8> {
    let mut c = Out::default();
    c.u32(1).u32(kind).u32(number).u32(service).bytes(handle);
    c.0
}

/// A reply: what the server verifies itself with and the results, or why it refused.
enum Reply<'a> {
    Accepted {
        verifier: &'a [u8],
        results: &'a [u8],
    },
    /// The context has to be opened again.
    Stale,
}

fn parse(reply: &[u8]) -> Result<Reply<'_>, i64> {
    let mut r = In(reply);
    let (_xid, kind, status) = (r.u32()?, r.u32()?, r.u32()?);
    if kind != 1 {
        return Err(-EIO);
    }
    if status != 0 {
        // Denied; an authentication error carries its reason.
        return match (r.u32()?, r.u32()?) {
            (1, CREDPROBLEM | CTXPROBLEM) => Ok(Reply::Stale),
            _ => Err(-EACCES),
        };
    }
    let _flavor = r.u32()?;
    let verifier = r.bytes()?;
    if r.u32()? != 0 {
        return Err(-EIO);
    }
    Ok(Reply::Accepted {
        verifier,
        results: r.0,
    })
}

impl Security {
    pub fn new(client: Arc<Client>, service: u32) -> Security {
        Security {
            client,
            service,
            contexts: BTreeMap::new(),
        }
    }

    /// Opens a context with calls to the `NULL` procedure.
    fn open(&self, rpc: &mut Rpc, to: (u32, u32), ticket: &Ticket) -> Result<Context, i64> {
        let (mut gss, mut token) = gss::start(ticket);
        let mut handle = Vec::new();
        let mut kind = INIT;
        loop {
            let credential = credential(kind, 0, self.service, &handle);
            let reply = rpc.transmit(&mut |xid| {
                let mut m = header(xid, (to.0, to.1, 0), &credential);
                // No verifier yet.
                m.u32(0).u32(0).bytes(&token);
                m.0
            })?;
            let Reply::Accepted { verifier, results } = parse(&reply)? else {
                return Err(-EACCES);
            };
            let mut r = In(results);
            handle = r.bytes()?.to_vec();
            let (major, _minor, window) = (r.u32()?, r.u32()?, r.u32()?);
            let answer = r.bytes()?;
            // Complete, or one more token wanted.
            if major > 1 {
                return Err(-EACCES);
            }
            if !answer.is_empty() {
                gss.accept(answer).map_err(|_| -EACCES)?;
            }
            if major == 0 {
                // The server signs the size of its window.
                if !gss.verify(&window.to_be_bytes(), verifier) {
                    return Err(-EACCES);
                }
                return Ok(Context {
                    gss,
                    handle,
                    number: 0,
                    end: ticket.end,
                });
            }
            (kind, token) = (CONTINUE_INIT, Vec::new());
        }
    }

    /// The call `to` (program, version, procedure) as `cred`'s user.
    pub fn call(
        &mut self,
        rpc: &mut Rpc,
        to: (u32, u32, u32),
        cred: Cred,
        args: &[u8],
    ) -> Result<Vec<u8>, i64> {
        let service = self.service;
        for _ in 0..3 {
            // A context does not outlive its ticket.
            let fresh = |c: &Context| c.end > super::kdc::now().0 + 30;
            let mut context = match self.contexts.remove(&cred.uid).filter(fresh) {
                Some(context) => context,
                None => {
                    let ticket = self.client.ticket(cred.uid).map_err(|_| -EACCES)?;
                    self.open(rpc, (to.0, to.1), &ticket)?
                }
            };
            let mut number = 0;
            let reply = rpc.transmit(&mut |xid| {
                // Every transmission has a number of its own: the server drops one repeated.
                context.number += 1;
                number = context.number;
                let credential = credential(DATA, number, service, &context.handle);
                let mut m = header(xid, to, &credential);
                let verifier = context.gss.sign(&m.0[4..]);
                m.u32(FLAVOR).bytes(&verifier);
                let mut numbered = number.to_be_bytes().to_vec();
                numbered.extend_from_slice(args);
                match service {
                    INTEGRITY => {
                        let mic = context.gss.sign(&numbered);
                        m.bytes(&numbered).bytes(&mic);
                    }
                    PRIVACY => {
                        let sealed = context.gss.seal(&numbered);
                        m.bytes(&sealed);
                    }
                    _ => m.0.extend_from_slice(args),
                }
                m.0
            })?;
            let Reply::Accepted { verifier, results } = parse(&reply)? else {
                continue;
            };
            if !context.gss.verify(&number.to_be_bytes(), verifier) {
                return Err(-EIO);
            }
            let results = unprotect(&context.gss, service, number, results).ok_or(-EIO)?;
            self.contexts.insert(cred.uid, context);
            return Ok(results);
        }
        Err(-EACCES)
    }
}

/// Checks and opens the results of a reply.
fn unprotect(gss: &gss::Context, service: u32, number: u32, results: &[u8]) -> Option<Vec<u8>> {
    let mut r = In(results);
    let numbered = match service {
        INTEGRITY => {
            let numbered = r.bytes().ok()?.to_vec();
            let mic = r.bytes().ok()?;
            gss.verify(&numbered, mic).then_some(numbered)?
        }
        PRIVACY => gss.open(r.bytes().ok()?)?,
        _ => return Some(results.to_vec()),
    };
    let (first, rest) = numbered.split_at_checked(4)?;
    (first == number.to_be_bytes()).then(|| rest.to_vec())
}
