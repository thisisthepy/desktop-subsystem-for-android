//! A socket of a host with POSIX calls (Linux, macOS) that others connect to, which a guest
//! process made.
//!
//! The host makes the socket of who came itself, when it is taken (`accept`), so nobody needs
//! one made before: the loop says when somebody is there, and the socket is taken then.

use super::Place;
use crate::links::host::{checked, Busy};
use crate::links::sockets::{self, last, number_of};
use crate::poll::{self, errno};
use std::net::SocketAddr;
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::sync::Arc;

/// The host makes the socket of who came itself.
pub(super) const GIVEN: bool = false;

pub(super) struct Socket {
    busy: Busy,
}

impl Socket {
    pub(super) fn new(
        socket: usize,
        at: SocketAddr,
        ipv6_alone: bool,
    ) -> Result<(Self, SocketAddr), i32> {
        // SAFETY: the caller gives the socket away.
        let busy = unsafe { Busy::of(socket) }.map_err(number_of)?;
        let here = busy
            .with(|socket| {
                if at.is_ipv6() {
                    let alone = libc::c_int::from(ipv6_alone);
                    sockets::set(socket, libc::IPPROTO_IPV6, libc::IPV6_V6ONLY, &alone);
                }
                sockets::have(socket, at)?;
                sockets::here(socket).ok_or_else(last)
            })
            .ok_or(super::GONE)??;
        Ok((Self { busy }, here))
    }

    pub(super) fn listen(&self, backlog: i32) -> Result<(), i32> {
        // SAFETY: the socket is open.
        let listened = self
            .busy
            .with(|socket| unsafe { libc::listen(socket, backlog) });
        match listened.ok_or(super::GONE)? {
            0 => Ok(()),
            _ => Err(last()),
        }
    }

    /// Has the loop tell `place` when somebody came, and takes their socket for `place`'s
    /// `next` then.
    pub(super) fn wait(&self, place: &Arc<Place>, _: &Next) -> Result<(), i32> {
        let place = place.clone();
        self.busy
            .when(false, Box::new(move |ready| came(&place, ready)))
            .map_err(number_of)
    }

    /// The port is free from here on.
    pub(super) fn abandon(&self) {
        self.busy.abandon();
    }

    pub(super) fn close(&self) {
        self.busy.close();
    }
}

fn came(place: &Arc<Place>, ready: bool) {
    let mut state = place.state();
    if !ready || state.over || state.next.is_none() {
        drop(state);
        return place.came(false);
    }
    let taken = place.socket.busy.with(|socket| {
        // Who came is asked of their socket later.
        checked(poll::accept(socket, true))
    });
    let known = match taken {
        Some(Ok(taken)) => {
            // SAFETY: made just now, and this function's own.
            let taken = unsafe { OwnedFd::from_raw_fd(taken as RawFd) };
            if let Some(next) = state.next.as_mut() {
                next.0 = Some(taken);
            }
            true
        }
        // Somebody who came went again before they were taken, or the host said so too soon: the
        // next one is waited for.
        Some(Err(errno::EAGAIN | errno::EINTR)) => {
            let waits = place.socket.busy.when(
                false,
                Box::new({
                    let place = place.clone();
                    move |ready| came(&place, ready)
                }),
            );
            if waits.is_ok() {
                return;
            }
            false
        }
        _ => false,
    };
    drop(state);
    place.came(known);
}

/// The socket of who came, once somebody did.
pub(super) struct Next(Option<OwnedFd>);

impl Next {
    /// A socket that a guest process made is not needed: the host makes the one of who came.
    pub(super) fn new(socket: Option<usize>, _: &Socket) -> Option<Self> {
        if let Some(socket) = socket {
            // SAFETY: the caller gives the socket away, which nothing else closes.
            drop(unsafe { OwnedFd::from_raw_fd(socket as RawFd) });
        }
        Some(Self(None))
    }

    pub(super) fn give(self) -> Option<usize> {
        self.0.map(|socket| socket.into_raw_fd() as usize)
    }
}
