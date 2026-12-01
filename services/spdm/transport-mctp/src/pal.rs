// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! MCTP binding for the `SpdmPal` transport traits (responder side).
//!
//! [`MctpPalTransport`] implements [`SpdmPalIoTransport`] over an MCTP
//! listener for message type 0x05. `recv_request`/`send_response` take
//! `&self`, so the listener and receive buffer sit behind `RefCell`s and the
//! [`MctpPalIo`] handle returned from `recv_request` keeps the receive buffer
//! borrowed (and owns the response channel) until it is dropped.

use core::cell::{RefCell, RefMut};
use core::marker::PhantomData;

use openprot_mctp_api::stack::{Stack, StackListener, StackReqChannel, StackRespChannel};
use openprot_mctp_api::{MctpClient, MctpListener, MctpReqChannel, MctpRespChannel};
use spdm_errors::{domain, PalErrorCode, PalResult, SUBDOMAIN_MCTP};
use spdm_stack::requester::RequesterTransport;
use spdm_traits::{Milliseconds, SpdmPalIo, SpdmPalIoKind, SpdmPalIoTransport};

/// MCTP message type for SPDM (DMTF DSP0236 §4.2.1).
const MCTP_MSG_TYPE_SPDM: u8 = 0x05;

/// Receive buffer size; also the transport MTU (SPDM DataTransferSize).
pub const MCTP_PAL_MTU: usize = 2048;

const fn mctp_err(code: u16) -> PalErrorCode {
    PalErrorCode::new(domain::SPDM, SUBDOMAIN_MCTP, code)
}

/// Listener could not be registered.
pub const ERR_LISTEN: PalErrorCode = mctp_err(0x0001);
/// `recv` failed.
pub const ERR_RECV: PalErrorCode = mctp_err(0x0002);
/// Received a non-SPDM MCTP message type.
pub const ERR_MSG_TYPE: PalErrorCode = mctp_err(0x0003);
/// `send` failed.
pub const ERR_SEND: PalErrorCode = mctp_err(0x0004);
/// A previous `Io` (or the listener) is still borrowed.
pub const ERR_BUSY: PalErrorCode = mctp_err(0x0005);

/// MCTP-backed [`SpdmPalIoTransport`] for a responder.
pub struct MctpPalTransport<'s, C: MctpClient> {
    listener: RefCell<StackListener<'s, C>>,
    rx: RefCell<[u8; MCTP_PAL_MTU]>,
}

impl<'s, C: MctpClient> MctpPalTransport<'s, C> {
    /// Register an SPDM listener on `stack`.
    pub fn new(stack: &'s Stack<C>) -> PalResult<Self> {
        let listener = stack.listener(MCTP_MSG_TYPE_SPDM, 0).map_err(|e| {
            pw_log::error!("MctpPalTransport: listener failed: {}", e.code as u32);
            ERR_LISTEN
        })?;
        pw_log::info!("MctpPalTransport: listener registered (msg_type=0x05)");
        Ok(Self {
            listener: RefCell::new(listener),
            rx: RefCell::new([0u8; MCTP_PAL_MTU]),
        })
    }
}

/// One received request: the payload plus the channel to answer it on.
pub struct MctpPalIo<'x, 's, C: MctpClient> {
    rx: RefMut<'x, [u8; MCTP_PAL_MTU]>,
    len: usize,
    resp: RefCell<StackRespChannel<'s, C>>,
    // Ties `Io<'x>` to the transport so `Self: 'x` is an implied bound.
    _transport: PhantomData<&'x MctpPalTransport<'s, C>>,
}

impl<C: MctpClient> SpdmPalIo for MctpPalIo<'_, '_, C> {
    fn kind(&self) -> SpdmPalIoKind {
        SpdmPalIoKind::Message
    }

    fn request(&self) -> &[u8] {
        &self.rx[..self.len]
    }
}

impl<'s, C: MctpClient> SpdmPalIoTransport for MctpPalTransport<'s, C> {
    type Io<'x>
        = MctpPalIo<'x, 's, C>
    where
        Self: 'x;

    fn secure_message_supported(&self) -> bool {
        false
    }

    fn header_size(&self) -> usize {
        0
    }

    // ponytail: heartbeat is feature-gated off, so no clock is needed; wire
    // the kernel monotonic clock here if `spdm-set-heartbeat` is ever enabled.
    fn now(&self) -> Milliseconds {
        Milliseconds(0)
    }

    fn mtu(&self) -> usize {
        MCTP_PAL_MTU
    }

    fn recv_request(&self) -> PalResult<Self::Io<'_>> {
        let mut listener = self.listener.try_borrow_mut().map_err(|_| ERR_BUSY)?;
        let mut rx = self.rx.try_borrow_mut().map_err(|_| ERR_BUSY)?;

        let (meta, payload, resp) = listener.recv(&mut *rx).map_err(|_| ERR_RECV)?;
        if meta.msg_type != MCTP_MSG_TYPE_SPDM {
            return Err(ERR_MSG_TYPE);
        }
        let len = payload.len();
        pw_log::info!(
            "recv_request: len={} [0]={:#04x} [1]={:#04x}",
            len as u32,
            payload.first().copied().unwrap_or(0) as u32,
            payload.get(1).copied().unwrap_or(0) as u32,
        );

        Ok(MctpPalIo {
            rx,
            len,
            resp: RefCell::new(resp),
            _transport: PhantomData,
        })
    }

    fn send_response(
        &self,
        io: &Self::Io<'_>,
        _kind: SpdmPalIoKind,
        msg: &mut [u8],
    ) -> PalResult<()> {
        // header_size() == 0, so `msg` is the complete SPDM message.
        pw_log::info!("send_response: len={}", msg.len() as u32);
        io.resp
            .try_borrow_mut()
            .map_err(|_| ERR_BUSY)?
            .send(msg)
            .map_err(|_| ERR_SEND)
    }
}

/// MCTP-backed [`RequesterTransport`]: one request channel to a fixed
/// responder EID. `send` and `recv` carry the raw SPDM message (no header).
pub struct MctpRequesterTransport<'s, C: MctpClient> {
    channel: StackReqChannel<'s, C>,
}

impl<'s, C: MctpClient> MctpRequesterTransport<'s, C> {
    /// Open a request channel to `remote_eid` on `stack`.
    pub fn new(stack: &'s Stack<C>, remote_eid: u8) -> PalResult<Self> {
        let channel = stack.req(remote_eid, 0).map_err(|e| {
            pw_log::error!("MctpRequesterTransport: req failed: {}", e.code as u32);
            ERR_LISTEN
        })?;
        Ok(Self { channel })
    }
}

impl<C: MctpClient> RequesterTransport for MctpRequesterTransport<'_, C> {
    fn send(&mut self, msg: &[u8]) -> PalResult<()> {
        self.channel
            .send(MCTP_MSG_TYPE_SPDM, msg)
            .map_err(|_| ERR_SEND)
    }

    fn recv(&mut self, buf: &mut [u8]) -> PalResult<usize> {
        let (meta, payload) = self.channel.recv(buf).map_err(|_| ERR_RECV)?;
        if meta.msg_type != MCTP_MSG_TYPE_SPDM {
            return Err(ERR_MSG_TYPE);
        }
        Ok(payload.len())
    }
}
