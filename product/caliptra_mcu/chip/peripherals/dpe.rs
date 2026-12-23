// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Client for the DICE Protection Environment (DPE) of the Caliptra core.
//!
//! This driver sends DPE commands with the `INVOKE_DPE_ECC384` and
//! `INVOKE_DPE_MLDSA87` mailbox commands, as caliptra-mcu-sw
//! `runtime/userspace/api/caliptra-api/src/dpe.rs` does. The mailbox requests
//! and response are defined in the caliptra-sw `caliptra-api` crate
//! (`api/src/mailbox.rs`). The DPE commands and responses are defined in the
//! `caliptra-dpe` crate (`dpe/src/commands` and `dpe/src/response.rs`). This
//! driver imports the layouts from those crates.
//!
//! The driver implements the `Sign`, `CertifyKey` and `GetCertificateChain`
//! traits of the DPE HAL: `CaliptraDpe` for the P-384 profile and
//! `CaliptraDpeMldsa87` for the MLDSA-87 profile. `CaliptraDpeChain`
//! implements the `CertificateChain` trait of the certificate HAL for the
//! certificate chain of either profile.
//!
//! Caliptra takes the locality of a command from the AXI user of the
//! mailbox request. When a command succeeds, its DPE returns the default
//! handle unchanged and replaces any other handle.
//!
//! # Profiles
//!
//! The mailbox command selects the profile. The two profiles use the same
//! contexts and handles, so a handle that a command of one profile returns
//! is the handle for the next command of either profile. For one context and
//! label, each profile derives its own key.
//!
//! `Sign` of the MLDSA-87 profile takes the message representative `mu` of
//! FIPS 204. The caller computes it from the public key that `CertifyKey`
//! returns.
//!
//! `INVOKE_DPE_MLDSA87` can return its response in the mailbox or write it
//! to memory over AXI. The driver reads it from the mailbox.
//!
//! # Errors and the handle
//!
//! `Sign` in the `caliptra-dpe` crate stores the new handle as its last step,
//! after every step that can fail. `CertifyKey` stores the new handle after
//! it has written the certificate. It then writes the response header in
//! front of the certificate. The header fits, because the certificate after
//! it fits. A response with an error status means that the DPE has not
//! replaced the handle. This holds for both profiles.
//!
//! The mailbox does not send the request when it reports
//! `MailboxError::Busy`, `RequestTooLarge`, `Unreadable` or `NotPermitted`,
//! so the DPE has not run.
//!
//! After every other mailbox error, and after
//! `CaliptraDpeError::InvalidResponse`, the DPE may have replaced a handle
//! that is not the default handle. This includes `CommandFailed`. Caliptra
//! fails the mailbox command in two cases: it rejects the request before the
//! DPE runs, or it has a fatal error, possibly while the DPE runs. The error
//! does not say which.
//!
//! `Sign` and `CertifyKey` do not replace the default handle, so a caller
//! that uses the default handle can send either command again after any
//! error.
//!
//! # Certificates
//!
//! The certificate chain of `GetCertificateChain` holds the LDevID, FMC alias
//! and runtime alias certificates, in that order. The runtime alias key signs
//! the certificates that `CertifyKey` returns. Each profile has its own
//! chain, with the keys and signatures of its algorithm.
//!
//! Caliptra returns X.509 certificates only to a caller of its privilege
//! level 0 (PL0). For another caller it fails the mailbox command, and the
//! driver returns `MailboxError::CommandFailed`.

#![no_std]

use caliptra_api::mailbox::{
    CommandId, InvokeDpeMldsa87Req, InvokeDpeReq, MailboxReqHeader, MailboxRespHeaderVarSize,
};
use caliptra_dpe::commands::{
    CertifyKeyCommand, CertifyKeyFlags, CertifyKeyMldsa87Cmd, CertifyKeyP384Cmd, Command,
    CommandHdr, GetCertificateChainCmd, SignFlags, SignMldsa87Cmd, SignP384Cmd,
};
use caliptra_dpe::response::{
    CertifyKeyMldsa87RespHdr, CertifyKeyP384RespHdr, GetCertificateChainResp, ResponseHdr,
    SignMlDsaResp, SignP384Resp,
};
use caliptra_dpe::DpeProfile;
use openprot_hal_blocking::certificate::{self, CertificateChain};
use openprot_hal_blocking::digest::Digest;
use openprot_hal_blocking::dpe::{
    CertificateFormat, CertifyKey, CertifyKeyOutput, ContextHandle, Error, ErrorKind, ErrorType,
    GetCertificateChain, Mldsa87ExternalMu, P384Sha384, Sign,
};
use openprot_hal_blocking::ecdsa::{P384PublicKey, P384Signature};
use openprot_hal_blocking::mldsa::{Mldsa87PublicKey, Mldsa87Signature, Mu};
use veer_caliptra_mailbox::{CaliptraMailbox, MailboxError, RequestPart, ResponsePart};
use zerocopy::{Immutable, IntoBytes, TryFromBytes};

/// The profile of a DPE command, which selects the mailbox command that
/// carries it.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
enum Profile {
    P384,
    Mldsa87,
}

impl Profile {
    /// The mailbox command that carries a DPE command of the profile.
    const fn mailbox_command(self) -> u32 {
        match self {
            Self::P384 => CommandId::INVOKE_DPE_ECC384.0,
            Self::Mldsa87 => CommandId::INVOKE_DPE_MLDSA87.0,
        }
    }

    const fn dpe(self) -> DpeProfile {
        match self {
            Self::P384 => DpeProfile::P384Sha384,
            Self::Mldsa87 => DpeProfile::Mldsa87,
        }
    }

    /// The words of the mailbox request between its checksum and its
    /// `data_size` field. `InvokeDpeMldsa87Req` has its flags there, and the
    /// address and size of the memory that Caliptra can write the response to
    /// over AXI. When the flags are 0, the response goes to the mailbox and
    /// Caliptra does not use the address and size.
    const fn request_prefix(self) -> &'static [u32] {
        match self {
            Self::P384 => &[],
            Self::Mldsa87 => &[0; MLDSA87_PREFIX_WORDS],
        }
    }
}

/// Size in words of the fields of an `InvokeDpeMldsa87Req` between its
/// checksum and its `data_size` field.
const MLDSA87_PREFIX_WORDS: usize = (size_of::<InvokeDpeMldsa87Req>()
    - size_of::<MailboxReqHeader>()
    - size_of::<u32>()
    - InvokeDpeMldsa87Req::DATA_MAX_SIZE)
    / 4;

/// DPE status codes (`DpeErrorCode` in the `caliptra-dpe` crate).
mod status {
    pub const NO_ERROR: u32 = 0;
    pub const INVALID_COMMAND: u32 = 2;
    pub const INVALID_ARGUMENT: u32 = 3;
    pub const INVALID_HANDLE: u32 = 0x80;
    pub const INVALID_LOCALITY: u32 = 0x81;
    pub const ARGUMENT_NOT_SUPPORTED: u32 = 0x83;
    /// `DpeErrorCode::Platform(PlatformError::CertificateChainError)`.
    pub const CERTIFICATE_CHAIN_ERROR: u32 = 0x0100_0001;
}

/// The body of an `INVOKE_DPE_ECC384` request that holds a `Sign` command:
/// `InvokeDpeReq` without its checksum, with the command as its data.
#[repr(C)]
#[derive(IntoBytes, Immutable)]
struct SignRequest {
    data_size: u32,
    header: CommandHdr,
    command: SignP384Cmd,
}

/// Size in bytes of the DPE command in a [`SignRequest`].
const SIGN_COMMAND_BYTES: usize = size_of::<CommandHdr>() + size_of::<SignP384Cmd>();

/// Size in words of a [`SignRequest`].
const SIGN_REQUEST_WORDS: usize = size_of::<SignRequest>() / 4;

const _: () = assert!(SIGN_COMMAND_BYTES <= InvokeDpeReq::DATA_MAX_SIZE);

/// The response to a [`SignRequest`]: `InvokeDpeResp` with the response to
/// the `Sign` command as its data.
///
/// When the DPE command fails, the data is only a `ResponseHdr`. The
/// mailbox driver leaves the rest of the buffer zero.
#[repr(C)]
#[derive(TryFromBytes)]
struct SignResponse {
    header: MailboxRespHeaderVarSize,
    dpe: SignP384Resp,
}

/// Size in words of a [`SignResponse`].
const SIGN_RESPONSE_WORDS: usize = size_of::<SignResponse>() / 4;

/// Size in bytes of the shortest valid response: the mailbox header and a
/// `ResponseHdr`.
const MIN_RESPONSE_BYTES: usize = size_of::<MailboxRespHeaderVarSize>() + size_of::<ResponseHdr>();

/// The body of an `INVOKE_DPE_ECC384` request that holds a `CertifyKey`
/// command.
#[repr(C)]
#[derive(IntoBytes, Immutable)]
struct CertifyKeyRequest {
    data_size: u32,
    header: CommandHdr,
    command: CertifyKeyP384Cmd,
}

/// Size in bytes of the DPE command in a [`CertifyKeyRequest`].
const CERTIFY_KEY_COMMAND_BYTES: usize = size_of::<CommandHdr>() + size_of::<CertifyKeyP384Cmd>();

/// Size in words of a [`CertifyKeyRequest`].
const CERTIFY_KEY_REQUEST_WORDS: usize = size_of::<CertifyKeyRequest>() / 4;

const _: () = assert!(CERTIFY_KEY_COMMAND_BYTES <= InvokeDpeReq::DATA_MAX_SIZE);

/// The start of the response to a [`CertifyKeyRequest`]. The certificate
/// follows it.
#[repr(C)]
#[derive(TryFromBytes)]
struct CertifyKeyResponse {
    header: MailboxRespHeaderVarSize,
    dpe: CertifyKeyP384RespHdr,
}

/// Size in words of a [`CertifyKeyResponse`].
const CERTIFY_KEY_RESPONSE_WORDS: usize = size_of::<CertifyKeyResponse>() / 4;

/// An `INVOKE_DPE_MLDSA87` request that holds a `Sign` command, from its
/// `data_size` field to its end: `InvokeDpeMldsa87Req` without the fields
/// before `data_size`, with the command as its data.
#[repr(C)]
#[derive(IntoBytes, Immutable)]
struct SignMldsa87Request {
    data_size: u32,
    header: CommandHdr,
    command: SignMldsa87Cmd,
}

/// Size in bytes of the DPE command in a [`SignMldsa87Request`].
const SIGN_MLDSA87_COMMAND_BYTES: usize = size_of::<CommandHdr>() + size_of::<SignMldsa87Cmd>();

/// Size in words of a [`SignMldsa87Request`].
const SIGN_MLDSA87_REQUEST_WORDS: usize = size_of::<SignMldsa87Request>() / 4;

const _: () = assert!(SIGN_MLDSA87_COMMAND_BYTES <= InvokeDpeMldsa87Req::DATA_MAX_SIZE);

/// The start of the response to a `Sign` or `CertifyKey` command of the
/// MLDSA-87 profile: the header of `InvokeDpeResp`, then the `resp_hdr` and
/// `new_context_handle` fields of `SignMlDsaResp` or
/// `CertifyKeyMldsa87RespHdr`.
///
/// The signature follows it in the response to `Sign`. The public key, the
/// size of the certificate and the certificate follow it in the response to
/// `CertifyKey`.
#[repr(C)]
#[derive(TryFromBytes)]
struct Mldsa87ResponseHead {
    header: MailboxRespHeaderVarSize,
    resp_hdr: ResponseHdr,
    new_context_handle: caliptra_dpe::context::ContextHandle,
}

/// Size in words of a [`Mldsa87ResponseHead`].
const MLDSA87_HEAD_WORDS: usize = size_of::<Mldsa87ResponseHead>() / 4;

// A `SignMlDsaResp` is the DPE part of the head, then the signature and one
// byte of padding, which are the words of an `Mldsa87Signature`.
const _: () = assert!(
    size_of::<SignMlDsaResp>()
        == size_of::<Mldsa87ResponseHead>() - size_of::<MailboxRespHeaderVarSize>()
            + Mldsa87Signature::WORDS * 4
);

/// An `INVOKE_DPE_MLDSA87` request that holds a `CertifyKey` command, from
/// its `data_size` field to its end.
#[repr(C)]
#[derive(IntoBytes, Immutable)]
struct CertifyKeyMldsa87Request {
    data_size: u32,
    header: CommandHdr,
    command: CertifyKeyMldsa87Cmd,
}

/// Size in bytes of the DPE command in a [`CertifyKeyMldsa87Request`].
const CERTIFY_KEY_MLDSA87_COMMAND_BYTES: usize =
    size_of::<CommandHdr>() + size_of::<CertifyKeyMldsa87Cmd>();

/// Size in words of a [`CertifyKeyMldsa87Request`].
const CERTIFY_KEY_MLDSA87_REQUEST_WORDS: usize = size_of::<CertifyKeyMldsa87Request>() / 4;

const _: () = assert!(CERTIFY_KEY_MLDSA87_COMMAND_BYTES <= InvokeDpeMldsa87Req::DATA_MAX_SIZE);

// A `CertifyKeyMldsa87RespHdr` is the DPE part of the head, the words of the
// public key and the size of the certificate. The certificate follows it.
const _: () = assert!(
    size_of::<CertifyKeyMldsa87RespHdr>()
        == size_of::<Mldsa87ResponseHead>() - size_of::<MailboxRespHeaderVarSize>()
            + Mldsa87PublicKey::WORDS * 4
            + size_of::<u32>()
);

/// The body of an `INVOKE_DPE_ECC384` request that holds a
/// `GetCertificateChain` command. An `INVOKE_DPE_MLDSA87` request has the
/// same words from its `data_size` field to its end.
#[repr(C)]
#[derive(IntoBytes, Immutable)]
struct ChainRequest {
    data_size: u32,
    header: CommandHdr,
    command: GetCertificateChainCmd,
}

/// Size in bytes of the DPE command in a [`ChainRequest`].
const CHAIN_COMMAND_BYTES: usize = size_of::<CommandHdr>() + size_of::<GetCertificateChainCmd>();

/// Size in words of a [`ChainRequest`].
const CHAIN_REQUEST_WORDS: usize = size_of::<ChainRequest>() / 4;

/// The start of the response to a [`ChainRequest`]: the header of
/// `InvokeDpeResp`, then the `resp_hdr` and `certificate_size` fields of
/// `GetCertificateChainResp`. The chain data follows it.
#[repr(C)]
#[derive(TryFromBytes)]
struct ChainResponse {
    header: MailboxRespHeaderVarSize,
    resp_hdr: ResponseHdr,
    certificate_size: u32,
}

/// Size in words of a [`ChainResponse`].
const CHAIN_RESPONSE_WORDS: usize = size_of::<ChainResponse>() / 4;

/// Size in bytes of the chain data field of a `GetCertificateChainResp`. One
/// command returns at most this many bytes of the chain. The field always has
/// this size. The bytes after the returned part of the chain are zero.
const CHAIN_DATA_BYTES: usize =
    size_of::<GetCertificateChainResp>() - size_of::<ResponseHdr>() - size_of::<u32>();

/// The largest number of `GetCertificateChain` commands that
/// [`CaliptraDpeChain::new`] sends to find the length of the chain. A chain
/// of 64 KB or longer needs more commands.
const MAX_CHAIN_PARTS: usize = 32;

/// Errors from the driver.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum CaliptraDpeError {
    /// The mailbox command failed.
    Mailbox(MailboxError),
    /// The response does not have the layout of a DPE response.
    InvalidResponse,
    /// The DPE command failed. The value is the DPE status code.
    Dpe(u32),
}

impl From<MailboxError> for CaliptraDpeError {
    fn from(error: MailboxError) -> Self {
        Self::Mailbox(error)
    }
}

impl Error for CaliptraDpeError {
    fn kind(&self) -> ErrorKind {
        match *self {
            Self::Mailbox(MailboxError::Busy) => ErrorKind::Busy,
            Self::Mailbox(MailboxError::Timeout) => ErrorKind::Timeout,
            Self::Mailbox(
                MailboxError::RequestTooLarge
                | MailboxError::Unreadable
                | MailboxError::NotPermitted,
            ) => ErrorKind::NotDelivered,
            Self::Mailbox(
                MailboxError::CommandFailed(_)
                | MailboxError::NoResponse
                | MailboxError::UnknownStatus(_)
                | MailboxError::InvalidChecksum
                | MailboxError::ServiceFailed,
            ) => ErrorKind::ResponseLost,
            Self::InvalidResponse => ErrorKind::InvalidResponse,
            Self::Dpe(status::INVALID_HANDLE) => ErrorKind::InvalidHandle,
            Self::Dpe(status::INVALID_LOCALITY) => ErrorKind::InvalidLocality,
            Self::Dpe(status::INVALID_ARGUMENT) => ErrorKind::InvalidArgument,
            Self::Dpe(status::INVALID_COMMAND | status::ARGUMENT_NOT_SUPPORTED) => {
                ErrorKind::NotSupported
            }
            Self::Dpe(_) => ErrorKind::Internal,
        }
    }
}

impl certificate::Error for CaliptraDpeError {
    fn kind(&self) -> certificate::ErrorKind {
        match *self {
            Self::Mailbox(MailboxError::Busy) => certificate::ErrorKind::Busy,
            _ => certificate::ErrorKind::ReadFailed,
        }
    }
}

/// Client that reaches the P-384 profile of the DPE of the Caliptra core
/// through the mailbox.
pub struct CaliptraDpe<'m> {
    mailbox: &'m dyn CaliptraMailbox,
}

impl<'m> CaliptraDpe<'m> {
    pub fn new(mailbox: &'m dyn CaliptraMailbox) -> Self {
        Self { mailbox }
    }

    /// Sends a DPE command of `profile` and stores the words of the mailbox
    /// response in the buffers of `response`, in order. Words that do not fit
    /// are discarded.
    ///
    /// `request` is the mailbox request from its `data_size` field to its
    /// end.
    ///
    /// Returns the length of the response in bytes.
    fn invoke(
        &self,
        profile: Profile,
        request: &[u32],
        response: &mut [ResponsePart<'_>],
    ) -> Result<usize, CaliptraDpeError> {
        let request = [
            RequestPart::Words(profile.request_prefix()),
            RequestPart::Words(request),
        ];
        let len = self
            .mailbox
            .execute(profile.mailbox_command(), &request, response)?;
        Ok(len)
    }

    /// Asks the DPE for `size` bytes of the certificate chain of `profile`,
    /// from byte `offset` of the chain, and stores them in `chain`. Bytes
    /// that do not fit in `chain` are discarded. `size` is at most
    /// [`CHAIN_DATA_BYTES`].
    ///
    /// Returns the number of bytes that the DPE returned, which is 0 when
    /// `offset` is at or after the end of the chain.
    fn chain_part(
        &self,
        profile: Profile,
        offset: u32,
        size: usize,
        chain: &mut [u8],
    ) -> Result<usize, CaliptraDpeError> {
        let request = ChainRequest {
            data_size: CHAIN_COMMAND_BYTES as u32,
            header: CommandHdr::new(profile.dpe(), Command::GET_CERTIFICATE_CHAIN),
            command: GetCertificateChainCmd {
                offset,
                size: size as u32,
            },
        };
        let request: [u32; CHAIN_REQUEST_WORDS] = zerocopy::transmute!(request);
        let mut head = [0u32; CHAIN_RESPONSE_WORDS];
        let len = self.invoke(
            profile,
            &request,
            &mut [ResponsePart::Words(&mut head), ResponsePart::Bytes(chain)],
        )?;
        let response: ChainResponse =
            zerocopy::try_transmute!(head).map_err(|_| CaliptraDpeError::InvalidResponse)?;
        match check_header(len, &response.resp_hdr) {
            // Caliptra's DPE reports this status when `offset` is at or after
            // the end of the chain.
            Err(CaliptraDpeError::Dpe(status::CERTIFICATE_CHAIN_ERROR)) => return Ok(0),
            result => result?,
        }
        let stored = response.certificate_size as usize;
        if stored > size
            || response.header.data_len as usize != size_of::<GetCertificateChainResp>()
            || len.checked_sub(size_of::<MailboxRespHeaderVarSize>())
                < Some(size_of::<GetCertificateChainResp>())
        {
            return Err(CaliptraDpeError::InvalidResponse);
        }
        Ok(stored)
    }

    /// Reads a part of the certificate chain of `profile`, as
    /// `GetCertificateChain::get_certificate_chain` does.
    fn read_chain(
        &self,
        profile: Profile,
        offset: usize,
        chain: &mut [u8],
    ) -> Result<usize, CaliptraDpeError> {
        // The command takes a 32-bit offset. An offset that does not fit in
        // 32 bits is after the end of the chain.
        let Ok(offset) = u32::try_from(offset) else {
            return Ok(0);
        };
        if chain.is_empty() {
            return Ok(0);
        }
        let size = chain.len().min(CHAIN_DATA_BYTES);
        self.chain_part(profile, offset, size, chain)
    }
}

/// Checks the header of the DPE response in a mailbox response of `len`
/// bytes.
fn check_header(len: usize, header: &ResponseHdr) -> Result<(), CaliptraDpeError> {
    if len < MIN_RESPONSE_BYTES || header.magic != ResponseHdr::DPE_RESPONSE_MAGIC {
        return Err(CaliptraDpeError::InvalidResponse);
    }
    if header.status != status::NO_ERROR {
        return Err(CaliptraDpeError::Dpe(header.status));
    }
    Ok(())
}

impl ErrorType for CaliptraDpe<'_> {
    type Error = CaliptraDpeError;
}

impl Sign<P384Sha384> for CaliptraDpe<'_> {
    fn sign(
        &mut self,
        handle: &ContextHandle,
        label: &[u8; 48],
        digest: &Digest<12>,
        signature: &mut P384Signature,
    ) -> Result<ContextHandle, Self::Error> {
        let request = SignRequest {
            data_size: SIGN_COMMAND_BYTES as u32,
            header: CommandHdr::new(DpeProfile::P384Sha384, Command::SIGN),
            command: SignP384Cmd {
                handle: caliptra_dpe::context::ContextHandle(handle.0),
                label: *label,
                flags: SignFlags(0),
                digest: zerocopy::transmute!(digest.value),
            },
        };
        let request: [u32; SIGN_REQUEST_WORDS] = zerocopy::transmute!(request);
        let mut response = [0u32; SIGN_RESPONSE_WORDS];
        let len = self.invoke(
            Profile::P384,
            &request,
            &mut [ResponsePart::Words(&mut response)],
        )?;
        if len < MIN_RESPONSE_BYTES {
            return Err(CaliptraDpeError::InvalidResponse);
        }
        let response: SignResponse =
            zerocopy::try_transmute!(response).map_err(|_| CaliptraDpeError::InvalidResponse)?;
        let SignP384Resp {
            resp_hdr,
            new_context_handle,
            sig_r,
            sig_s,
        } = response.dpe;
        if resp_hdr.magic != ResponseHdr::DPE_RESPONSE_MAGIC {
            return Err(CaliptraDpeError::InvalidResponse);
        }
        if resp_hdr.status != status::NO_ERROR {
            return Err(CaliptraDpeError::Dpe(resp_hdr.status));
        }
        if response.header.data_len as usize != size_of::<SignP384Resp>()
            || len < size_of::<SignResponse>()
        {
            return Err(CaliptraDpeError::InvalidResponse);
        }
        *signature = P384Signature::new(sig_r, sig_s);
        Ok(ContextHandle(new_context_handle.0))
    }
}

impl CertifyKey<P384Sha384> for CaliptraDpe<'_> {
    fn certify_key(
        &mut self,
        handle: &ContextHandle,
        label: &[u8; 48],
        format: CertificateFormat,
        public_key: &mut P384PublicKey,
        certificate: &mut [u8],
    ) -> Result<CertifyKeyOutput, Self::Error> {
        let request = CertifyKeyRequest {
            data_size: CERTIFY_KEY_COMMAND_BYTES as u32,
            header: CommandHdr::new(DpeProfile::P384Sha384, Command::CERTIFY_KEY),
            command: CertifyKeyP384Cmd {
                handle: caliptra_dpe::context::ContextHandle(handle.0),
                flags: CertifyKeyFlags(0),
                format: match format {
                    CertificateFormat::X509 => CertifyKeyCommand::FORMAT_X509,
                    CertificateFormat::Csr => CertifyKeyCommand::FORMAT_CSR,
                },
                label: *label,
            },
        };
        let request: [u32; CERTIFY_KEY_REQUEST_WORDS] = zerocopy::transmute!(request);
        let mut head = [0u32; CERTIFY_KEY_RESPONSE_WORDS];
        let len = self.invoke(
            Profile::P384,
            &request,
            &mut [
                ResponsePart::Words(&mut head),
                ResponsePart::Bytes(certificate),
            ],
        )?;
        let response: CertifyKeyResponse =
            zerocopy::try_transmute!(head).map_err(|_| CaliptraDpeError::InvalidResponse)?;
        let CertifyKeyP384RespHdr {
            resp_hdr,
            new_context_handle,
            derived_pubkey_x,
            derived_pubkey_y,
            cert_size,
        } = response.dpe;
        check_header(len, &resp_hdr)?;
        let certificate_len = cert_size as usize;
        let data_len = size_of::<CertifyKeyP384RespHdr>()
            .checked_add(certificate_len)
            .ok_or(CaliptraDpeError::InvalidResponse)?;
        if response.header.data_len as usize != data_len
            || len.checked_sub(size_of::<MailboxRespHeaderVarSize>()) < Some(data_len)
        {
            return Err(CaliptraDpeError::InvalidResponse);
        }
        *public_key = P384PublicKey::new(derived_pubkey_x, derived_pubkey_y);
        Ok(CertifyKeyOutput {
            handle: ContextHandle(new_context_handle.0),
            certificate_len,
        })
    }
}

impl GetCertificateChain<P384Sha384> for CaliptraDpe<'_> {
    fn get_certificate_chain(
        &mut self,
        offset: usize,
        chain: &mut [u8],
    ) -> Result<usize, Self::Error> {
        self.read_chain(Profile::P384, offset, chain)
    }
}

/// Client that reaches the MLDSA-87 profile of the DPE of the Caliptra core
/// through the mailbox.
pub struct CaliptraDpeMldsa87<'m> {
    dpe: CaliptraDpe<'m>,
}

impl<'m> CaliptraDpeMldsa87<'m> {
    pub fn new(mailbox: &'m dyn CaliptraMailbox) -> Self {
        Self {
            dpe: CaliptraDpe::new(mailbox),
        }
    }
}

impl ErrorType for CaliptraDpeMldsa87<'_> {
    type Error = CaliptraDpeError;
}

impl Sign<Mldsa87ExternalMu> for CaliptraDpeMldsa87<'_> {
    fn sign(
        &mut self,
        handle: &ContextHandle,
        label: &[u8; 48],
        digest: &Mu,
        signature: &mut Mldsa87Signature,
    ) -> Result<ContextHandle, Self::Error> {
        let request = SignMldsa87Request {
            data_size: SIGN_MLDSA87_COMMAND_BYTES as u32,
            header: CommandHdr::new(DpeProfile::Mldsa87, Command::SIGN),
            command: SignMldsa87Cmd {
                handle: caliptra_dpe::context::ContextHandle(handle.0),
                label: *label,
                flags: SignFlags(0),
                digest: zerocopy::transmute!(digest.value),
            },
        };
        let request: [u32; SIGN_MLDSA87_REQUEST_WORDS] = zerocopy::transmute!(request);
        // The words of the signature follow the head. The last one holds
        // the byte of padding, which Caliptra sets to zero.
        let mut head = [0u32; MLDSA87_HEAD_WORDS];
        let len = self.dpe.invoke(
            Profile::Mldsa87,
            &request,
            &mut [
                ResponsePart::Words(&mut head),
                ResponsePart::Words(&mut signature.0),
            ],
        )?;
        let response: Mldsa87ResponseHead =
            zerocopy::try_transmute!(head).map_err(|_| CaliptraDpeError::InvalidResponse)?;
        check_header(len, &response.resp_hdr)?;
        if response.header.data_len as usize != size_of::<SignMlDsaResp>()
            || len.checked_sub(size_of::<MailboxRespHeaderVarSize>())
                < Some(size_of::<SignMlDsaResp>())
        {
            return Err(CaliptraDpeError::InvalidResponse);
        }
        Ok(ContextHandle(response.new_context_handle.0))
    }
}

impl CertifyKey<Mldsa87ExternalMu> for CaliptraDpeMldsa87<'_> {
    fn certify_key(
        &mut self,
        handle: &ContextHandle,
        label: &[u8; 48],
        format: CertificateFormat,
        public_key: &mut Mldsa87PublicKey,
        certificate: &mut [u8],
    ) -> Result<CertifyKeyOutput, Self::Error> {
        let request = CertifyKeyMldsa87Request {
            data_size: CERTIFY_KEY_MLDSA87_COMMAND_BYTES as u32,
            header: CommandHdr::new(DpeProfile::Mldsa87, Command::CERTIFY_KEY),
            command: CertifyKeyMldsa87Cmd {
                handle: caliptra_dpe::context::ContextHandle(handle.0),
                flags: CertifyKeyFlags(0),
                format: match format {
                    CertificateFormat::X509 => CertifyKeyCommand::FORMAT_X509,
                    CertificateFormat::Csr => CertifyKeyCommand::FORMAT_CSR,
                },
                label: *label,
            },
        };
        let request: [u32; CERTIFY_KEY_MLDSA87_REQUEST_WORDS] = zerocopy::transmute!(request);
        let mut head = [0u32; MLDSA87_HEAD_WORDS];
        // The public key, the size of the certificate and the certificate
        // follow the head.
        let mut cert_size = 0u32;
        let len = self.dpe.invoke(
            Profile::Mldsa87,
            &request,
            &mut [
                ResponsePart::Words(&mut head),
                ResponsePart::Words(&mut public_key.0),
                ResponsePart::Words(core::slice::from_mut(&mut cert_size)),
                ResponsePart::Bytes(certificate),
            ],
        )?;
        let response: Mldsa87ResponseHead =
            zerocopy::try_transmute!(head).map_err(|_| CaliptraDpeError::InvalidResponse)?;
        check_header(len, &response.resp_hdr)?;
        let certificate_len = cert_size as usize;
        let data_len = size_of::<CertifyKeyMldsa87RespHdr>()
            .checked_add(certificate_len)
            .ok_or(CaliptraDpeError::InvalidResponse)?;
        if response.header.data_len as usize != data_len
            || len.checked_sub(size_of::<MailboxRespHeaderVarSize>()) < Some(data_len)
        {
            return Err(CaliptraDpeError::InvalidResponse);
        }
        Ok(CertifyKeyOutput {
            handle: ContextHandle(response.new_context_handle.0),
            certificate_len,
        })
    }
}

impl GetCertificateChain<Mldsa87ExternalMu> for CaliptraDpeMldsa87<'_> {
    fn get_certificate_chain(
        &mut self,
        offset: usize,
        chain: &mut [u8],
    ) -> Result<usize, Self::Error> {
        self.dpe.read_chain(Profile::Mldsa87, offset, chain)
    }
}

/// The certificate chain of one profile of Caliptra's DPE: the LDevID, FMC
/// alias and runtime alias certificates.
///
/// A read sends `GetCertificateChain` commands until `buf` is full or the
/// chain ends. The chain is not kept in the memory of the MCU.
pub struct CaliptraDpeChain<'m> {
    dpe: CaliptraDpe<'m>,
    profile: Profile,
    /// Length of the chain in bytes.
    len: usize,
}

impl<'m> CaliptraDpeChain<'m> {
    /// The chain of the P-384 profile.
    ///
    /// Asks the DPE for the length of the chain, which takes one command for
    /// each [`CHAIN_DATA_BYTES`] bytes of the chain.
    ///
    /// # Errors
    ///
    /// `CaliptraDpeError::InvalidResponse` when the chain is 64 KB or
    /// longer.
    pub fn new(mailbox: &'m dyn CaliptraMailbox) -> Result<Self, CaliptraDpeError> {
        Self::with_profile(mailbox, Profile::P384)
    }

    /// The chain of the MLDSA-87 profile.
    ///
    /// Asks the DPE for the length of the chain, as [`new`](Self::new) does.
    ///
    /// # Errors
    ///
    /// `CaliptraDpeError::InvalidResponse` when the chain is 64 KB or
    /// longer.
    pub fn new_mldsa87(mailbox: &'m dyn CaliptraMailbox) -> Result<Self, CaliptraDpeError> {
        Self::with_profile(mailbox, Profile::Mldsa87)
    }

    fn with_profile(
        mailbox: &'m dyn CaliptraMailbox,
        profile: Profile,
    ) -> Result<Self, CaliptraDpeError> {
        let dpe = CaliptraDpe::new(mailbox);
        let mut len = 0usize;
        for _ in 0..MAX_CHAIN_PARTS {
            let offset = u32::try_from(len).map_err(|_| CaliptraDpeError::InvalidResponse)?;
            let part = dpe.chain_part(profile, offset, CHAIN_DATA_BYTES, &mut [])?;
            len = len.saturating_add(part);
            if part < CHAIN_DATA_BYTES {
                return Ok(Self { dpe, profile, len });
            }
        }
        Err(CaliptraDpeError::InvalidResponse)
    }
}

impl certificate::ErrorType for CaliptraDpeChain<'_> {
    type Error = CaliptraDpeError;
}

impl CertificateChain for CaliptraDpeChain<'_> {
    fn len(&mut self) -> Result<usize, Self::Error> {
        Ok(self.len)
    }

    fn read(&mut self, offset: usize, buf: &mut [u8]) -> Result<usize, Self::Error> {
        let mut stored = 0usize;
        while let Some(rest) = buf.get_mut(stored..).filter(|rest| !rest.is_empty()) {
            let Some(part_offset) = offset.checked_add(stored) else {
                break;
            };
            let part = self.dpe.read_chain(self.profile, part_offset, rest)?;
            if part == 0 {
                break;
            }
            stored = stored.saturating_add(part);
        }
        Ok(stored)
    }
}
