// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! Host side of the VeeR SPDM test. The host is the SPDM requester: it boots
//! the firmware through `caliptra_mcu_hw_model` with an I3C socket, sends each
//! SPDM request as an MCTP message over I3C and reads the response.
//!
//! The test negotiates a connection (`GET_VERSION`, `GET_CAPABILITIES` and
//! `NEGOTIATE_ALGORITHMS`) and checks each response. It then reads the
//! digest of the certificate chain of slot 0 with `GET_DIGESTS` and the chain
//! itself with `GET_CERTIFICATE`. It checks that the chain holds four
//! certificates, that its root hash is the hash of the first one, and that
//! the digest is the hash of the chain. It checks that each certificate
//! after the first names the subject of the certificate before it as its
//! issuer and is signed by that certificate's key. The chain does not hold
//! the certificate of the key that signed the first certificate, so the
//! test does not check that signature.
//!
//! The test then sends `CHALLENGE` and checks that the key of the last
//! certificate signed `CHALLENGE_AUTH`. The signature covers every request
//! and response from `GET_VERSION` to `CHALLENGE_AUTH`, without the
//! signature itself. The test records them.
//!
//! The test then reads the measurements with `GET_MEASUREMENTS`. The
//! responder has one measurement, whose value is a quote of Caliptra's PCRs.
//! The signed `MEASUREMENTS` response does not fit in one message, so the
//! test reads it in chunks with `CHUNK_GET`. It checks that the key of the
//! last certificate signed the response, that the digest of the quote is
//! the hash of the PCRs and the nonce of the quote, and that the key of the
//! second certificate, the FMC alias certificate, signed the quote. The
//! order in which Caliptra hashes the bytes of the nonce differs between the
//! emulator and the FPGA (see `//product/caliptra_mcu/chip/peripherals:pcr_quote`). Each
//! chunk but the last fills an MCTP message.
//!
//! The test then starts a session. It sends `KEY_EXCHANGE` with an ECDH
//! P-384 public key and checks that the key of the last certificate signed
//! `KEY_EXCHANGE_RSP`. It derives the handshake secrets from the shared
//! secret and the transcript, as the key schedule of SPDM does, and checks
//! the `ResponderVerifyData` of the response. It sends `FINISH` in a secured
//! message and derives the data secrets. In secured messages, it reads the
//! signed `MEASUREMENTS` response in chunks, checks its signature, and sends
//! `END_SESSION`. These chunks are smaller, so that their secured messages
//! fit in MCTP messages, and the signature starts in one chunk and ends in
//! the next. A secured message is the payload of an MCTP message of
//! type 6 (DSP0276 1.1.1 section 5): the session ID, the low two bytes of
//! the sequence number, a length, the ciphertext and the tag. The plaintext
//! is a length, the MCTP message type of SPDM and the SPDM message.
//!
//! Last, it sends two requests for a slot that has no chain,
//! `GET_CERTIFICATE` and `CHALLENGE`, and checks that the responder answers
//! each with an error. It checks that the responder still answers
//! `GET_VERSION`.
//!
//! The MCTP and I3C helpers are copies of those in the host test of
//! `//product/caliptra_mcu/tests/mctp_i3c`.
//!
//! TODO: build the requests and parse the responses with an SPDM requester
//! library. The test writes each request byte by byte and reads the response
//! fields at fixed offsets.
//!
//! The same binary runs on the emulator (x86_64) and on the VCK190, where the
//! model forwards the socket to the FPGA's I3C host controller.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use caliptra_mcu_hw_model::McuHwModel;
use caliptra_mcu_testing_common::i3c_socket::BufferedStream;
use mctp_i3c_ids::{HOST_EID, OWN_EID};
use p384::ecdsa::signature::hazmat::PrehashVerifier;
use p384::ecdsa::{Signature, VerifyingKey};
use p384::elliptic_curve::point::AffineCoordinates;
use p384::elliptic_curve::sec1::ToSec1Point;
use sha2::{Digest, Sha384, Sha512};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::{Duration, Instant};
use test_boot_files::BootFiles;
use x509_cert::certificate::{CertificateInner, Raw};
use x509_cert::der::{Decode, Encode};

const TARGET_EID: u8 = OWN_EID;

/// The MCTP message type of SPDM (DSP0239).
const SPDM_MSG_TYPE: u8 = 5;

/// The MCTP message type of a secured message (DSP0239).
const SECURED_MSG_TYPE: u8 = 6;

/// The MCTP transport header is 4 bytes; the message body (type byte, payload)
/// follows it.
const MCTP_HEADER_LEN: usize = 4;

/// Largest packet the host writes, header included: the MCTP baseline, a
/// 64-byte payload and the header.
const MAX_PACKET: usize = MCTP_HEADER_LEN + 64;

/// Largest packet the target sends, header included.
const MAX_REPLY_PACKET: usize = 254;

/// Logged by `spdm_responder.rs` once its listener is armed.
const READY: &str = "spdm responder: waiting for request";

const TIMEOUT_SECS: u64 = 120;

/// Time to let the target drain one write before the next.
const WRITE_GAP: Duration = Duration::from_millis(50);

/// The least the target's clock must advance during a gap.
const MIN_GAP_CYCLES: u64 = 150_000;

/// SPDM version 1.0, which `GET_VERSION` and `VERSION` always use.
const SPDM_10: u8 = 0x10;

/// SPDM version 1.2, the highest that the responder supports.
const SPDM_12: u8 = 0x12;

// Request and response codes (DSP0274).
const GET_DIGESTS: u8 = 0x81;
const GET_CERTIFICATE: u8 = 0x82;
const CHALLENGE: u8 = 0x83;
const GET_VERSION: u8 = 0x84;
const CHUNK_GET: u8 = 0x86;
const GET_MEASUREMENTS: u8 = 0xe0;
const GET_CAPABILITIES: u8 = 0xe1;
const NEGOTIATE_ALGORITHMS: u8 = 0xe3;
const KEY_EXCHANGE: u8 = 0xe4;
const FINISH: u8 = 0xe5;
const END_SESSION: u8 = 0xec;
const DIGESTS: u8 = 0x01;
const CERTIFICATE: u8 = 0x02;
const CHALLENGE_AUTH: u8 = 0x03;
const VERSION: u8 = 0x04;
const CHUNK_RESPONSE: u8 = 0x06;
const MEASUREMENTS: u8 = 0x60;
const CAPABILITIES: u8 = 0x61;
const ALGORITHMS: u8 = 0x63;
const KEY_EXCHANGE_RSP: u8 = 0x64;
const FINISH_RSP: u8 = 0x65;
const END_SESSION_ACK: u8 = 0x6c;
const ERROR: u8 = 0x7f;

/// The SPDM error code `InvalidRequest`.
const INVALID_REQUEST: u8 = 0x01;

/// The SPDM error code `UnexpectedRequest`.
const UNEXPECTED_REQUEST: u8 = 0x04;

/// The SPDM error code `LargeResponse`.
const LARGE_RESPONSE: u8 = 0x0f;

/// The `CERT_CAP` responder capability flag.
const CERT_CAP: u32 = 1 << 1;

/// The `CHAL_CAP` responder capability flag.
const CHAL_CAP: u32 = 1 << 2;

/// The value of the `MEAS_CAP` responder capability field for a responder
/// that signs its measurements.
const MEAS_CAP_SIGNED: u32 = 2 << 3;

/// The `ENCRYPT_CAP` capability flag of a requester or a responder.
const ENCRYPT_CAP: u32 = 1 << 6;

/// The `MAC_CAP` capability flag of a requester or a responder.
const MAC_CAP: u32 = 1 << 7;

/// The `KEY_EX_CAP` capability flag of a requester or a responder.
const KEY_EX_CAP: u32 = 1 << 9;

/// The `CHUNK_CAP` capability flag of a requester or a responder.
const CHUNK_CAP: u32 = 1 << 17;

/// `MeasurementSpecification` bit for the DMTF measurement specification.
const DMTF_MEASUREMENT_SPEC: u8 = 1 << 0;

/// `MeasurementHashAlgo` bit for SHA-384.
const MEASUREMENT_HASH_SHA_384: u32 = 1 << 2;

/// The `ALIAS_CERT_CAP` responder capability flag, which `spdm-stack` always
/// advertises.
const ALIAS_CERT_CAP: u32 = 1 << 18;

/// Size in bytes of a SHA-384 hash.
const HASH_LEN: usize = 48;

/// Size in bytes of a nonce.
const NONCE_LEN: usize = 32;

/// Size in bytes of an ECDSA P-384 signature in SPDM: `r`, then `s`, of 48
/// bytes each.
const SIGNATURE_LEN: usize = 96;

/// The version string of SPDM 1.2. The prefix of a message that an SPDM 1.2
/// endpoint signs starts with four copies of it.
const SIGNING_VERSION: &[u8; 16] = b"dmtf-spdm-v1.2.*";

/// Size in bytes of that prefix: the copies, zero bytes and then a string
/// that names the signed response.
const SIGNING_PREFIX_LEN: usize = 100;

/// The end of the prefix for `CHALLENGE_AUTH`.
const CHALLENGE_AUTH_CONTEXT: &[u8] = b"responder-challenge_auth signing";

/// The end of the prefix for `MEASUREMENTS`.
const MEASUREMENTS_CONTEXT: &[u8] = b"responder-measurements signing";

/// The index of the responder's measurement.
const MEASUREMENT_INDEX: u8 = 0xfd;

/// The `DMTFSpecMeasurementValueType` of the measurement: a freeform
/// manifest (4) that is not hashed (bit 7).
const MEASUREMENT_VALUE_TYPE: u8 = 0x84;

/// Size in bytes of the header of a measurement block: the index, the
/// measurement specification and the size of the measurement (2 bytes),
/// then the value type and the size of the value (2 bytes).
const MEASUREMENT_BLOCK_HEADER_LEN: usize = 7;

/// Number of PCRs in a quote, and the size in bytes of each.
const PCR_COUNT: usize = 32;
const PCR_LEN: usize = 48;

/// Size in bytes of a quote of Caliptra's PCRs: the PCRs, a nonce, a reset
/// counter (4 bytes) for each PCR, a digest (48 bytes) and an ECDSA P-384
/// signature.
const QUOTE_LEN: usize = PCR_COUNT * PCR_LEN + NONCE_LEN + PCR_COUNT * 4 + 48 + SIGNATURE_LEN;

/// Size in bytes of the header of an SPDM certificate chain: the length of
/// the chain (2 bytes) and a reserved field (2 bytes). The root hash follows
/// the header.
const CHAIN_HEADER_LEN: usize = 4;

/// The number of bytes of the chain that one `GET_CERTIFICATE` request asks
/// for.
const CERTIFICATE_PORTION: u16 = 500;

/// The number of certificates in the chain: the LDevID, FMC alias and
/// runtime alias certificates of Caliptra, and the leaf certificate.
const CHAIN_CERTIFICATES: usize = 4;

/// The largest MCTP message that the responder's MCTP server accepts or
/// sends, without the message type (`MAX_MCTP_MESSAGE` in
/// `product/caliptra_mcu/spdm/platform.rs`). Outside a session, the
/// responder sends and accepts SPDM messages of this size without chunks.
const MAX_MCTP_MESSAGE: usize = 1032;

/// The largest SPDM message that the responder sends or accepts in a session
/// without chunks: the secured message of an SPDM message this long fills an
/// MCTP message. The responder advertises it as its `DataTransferSize`.
const MAX_SESSION_SPDM_MESSAGE: u32 = 1005;

/// The `DataTransferSize` and `MaxSPDMmsgSize` of this requester: the
/// largest SPDM message that it reads without chunks, and in chunks.
const MAX_LARGE_SPDM_MESSAGE: u32 = 4096;

/// The header of the first `CHUNK_RESPONSE` of a response.
const FIRST_CHUNK_HEADER_LEN: usize = 16;

/// `BaseAsymAlgo` bit for ECDSA with NIST P-384.
const ECDSA_P384: u32 = 1 << 7;

/// `BaseHashAlgo` bit for SHA-384.
const SHA_384: u32 = 1 << 1;

/// The algorithm structures of `NEGOTIATE_ALGORITHMS` and `ALGORITHMS` for a
/// session: each is [AlgType][AlgCount][AlgSupported x2]. An `AlgCount` of
/// 0x20 is two bytes of fixed algorithms and no extended ones. The types are
/// DHE (2) with secp384r1, AEAD (3) with AES-256-GCM and key schedule (5)
/// with SPDM's.
const SESSION_ALGORITHMS: [u8; 12] = [
    2, 0x20, 0x10, 0x00, // DHE
    3, 0x20, 0x02, 0x00, // AEAD
    5, 0x20, 0x01, 0x00, // key schedule
];

/// The length of an ECDH P-384 public key in `ExchangeData`: the two
/// coordinates of the point.
const EXCHANGE_DATA_LEN: usize = 96;

/// The private ECDH key of the requester. The test does not need a random
/// key.
const ECDH_PRIVATE_KEY: [u8; 48] = [0x17; 48];

/// The `ReqSessionID` of the session that the test starts.
const REQ_SESSION_ID: u16 = 0x5153;

/// The end of the prefix for `KEY_EXCHANGE_RSP`.
const KEY_EXCHANGE_RSP_CONTEXT: &[u8] = b"responder-key_exchange_rsp signing";

/// The version string in the labels of the key schedule of SPDM 1.2.
const KEY_SCHEDULE_VERSION: &[u8; 8] = b"spdm1.2 ";

/// The header of a secured message: [session ID x4][sequence number x2]
/// [length x2]. The sequence number field holds the low two bytes of the
/// sequence number of the message. The length counts the ciphertext and the
/// tag.
const SECURED_HEADER_LEN: usize = 8;

/// The length of an AES-256-GCM tag.
const TAG_LEN: usize = 16;

/// The MCTP packets of a message: the body (type byte, then payload) cut into
/// packets of at most `MAX_PACKET` bytes, each with a transport header (version 1,
/// `dest`, `src`, flags). Flags: SOM on the first, EOM on the last, a 2-bit packet
/// sequence number, the tag owner bit (set for a request, clear for a response),
/// and `tag`.
fn message_packets(body: &[u8], tag: u8, tag_owner: bool, dest: u8, src: u8) -> Vec<Vec<u8>> {
    let chunks: Vec<&[u8]> = body.chunks(MAX_PACKET - MCTP_HEADER_LEN).collect();
    let last = chunks.len() - 1;
    chunks
        .iter()
        .enumerate()
        .map(|(i, chunk)| {
            let mut flags = (tag & 0x07) | (((i & 0x03) as u8) << 4);
            if tag_owner {
                flags |= 0x08;
            }
            if i == 0 {
                flags |= 0x80;
            }
            if i == last {
                flags |= 0x40;
            }
            let mut packet = vec![0x01, dest, src, flags];
            packet.extend_from_slice(chunk);
            packet
        })
        .collect()
}

/// Step the model until `term` appears in the MCU log, accumulated in `log`.
/// Panics on a fatal error or timeout.
fn wait_for_log(hw: &mut impl McuHwModel, log: &mut String, term: &str) {
    let start = Instant::now();
    hw.step_until(|m| {
        let out = m.output().take(usize::MAX);
        if !out.is_empty() {
            print!("{out}");
            log.push_str(&out);
        }
        log.contains(term)
            || m.mci_fw_fatal_error().is_some()
            || start.elapsed().as_secs() > TIMEOUT_SECS
    });
    assert_eq!(hw.mci_fw_fatal_error(), None, "firmware hit a fatal error");
    assert!(
        log.contains(term),
        "timed out waiting for {term:?} in the MCU log"
    );
}

/// Step the model for at least `gap` of wall-clock time and `MIN_GAP_CYCLES` cycles.
fn step_for(hw: &mut impl McuHwModel, log: &mut String, gap: Duration) {
    let start = Instant::now();
    let c0 = hw.cycle_count();
    hw.step_until(|m| {
        let out = m.output().take(usize::MAX);
        if !out.is_empty() {
            print!("{out}");
            log.push_str(&out);
        }
        (start.elapsed() >= gap && m.cycle_count() - c0 >= MIN_GAP_CYCLES)
            || m.mci_fw_fatal_error().is_some()
    });

    assert_eq!(hw.mci_fw_fatal_error(), None, "firmware hit a fatal error");
}

/// Read one reply packet: wait for the target's IBI, then for the read it
/// triggers. Returns the packet with its PEC already checked and stripped.
fn read_packet(
    hw: &mut impl McuHwModel,
    stream: &mut BufferedStream,
    log: &mut String,
    target_addr: u8,
) -> Vec<u8> {
    let mut packet: Option<Vec<u8>> = None;
    let mut got_ibi = false;
    let start = Instant::now();
    hw.step_until(|m| {
        let out = m.output().take(usize::MAX);
        if !out.is_empty() {
            print!("{out}");
            log.push_str(&out);
        }
        if !got_ibi {
            got_ibi = stream.receive_ibi(target_addr);
        } else if let Some(data) = stream.receive_private_read(target_addr) {
            packet = Some(data);
        }
        packet.is_some()
            || m.mci_fw_fatal_error().is_some()
            || start.elapsed().as_secs() > TIMEOUT_SECS
    });
    assert_eq!(hw.mci_fw_fatal_error(), None, "firmware hit a fatal error");
    packet.unwrap_or_else(|| panic!("no reply packet read from the target (IBI seen: {got_ibi})"))
}

/// Write each packet to the target, leaving it time to drain its receive FIFO
/// after each.
fn send_packets(
    hw: &mut impl McuHwModel,
    stream: &mut BufferedStream,
    log: &mut String,
    target_addr: u8,
    packets: Vec<Vec<u8>>,
) {
    for packet in packets {
        assert!(
            stream.send_private_write(target_addr, packet),
            "I3C socket closed before the write"
        );
        step_for(hw, log, WRITE_GAP);
    }
}

/// Read one message from the target and reassemble it. Returns the tag, the
/// tag owner bit and the body (the type byte, then the payload).
fn read_message(
    hw: &mut impl McuHwModel,
    stream: &mut BufferedStream,
    log: &mut String,
    target_addr: u8,
) -> (u8, bool, Vec<u8>) {
    let mut body = Vec::new();
    loop {
        let packet = read_packet(hw, stream, log, target_addr);
        // [ver][dest = host][src = target][flags][body...]
        assert!(
            packet.len() > MCTP_HEADER_LEN,
            "packet too short: {packet:02x?}"
        );
        assert!(
            packet.len() <= MAX_REPLY_PACKET,
            "packet of {} bytes is over the MTU",
            packet.len()
        );
        let flags = packet[3];
        assert_eq!(packet[0] & 0x0f, 0x01, "MCTP header version");
        assert_eq!(packet[1], HOST_EID, "destination EID");
        assert_eq!(packet[2], TARGET_EID, "source EID");
        assert_eq!(
            flags & 0x80 != 0,
            body.is_empty(),
            "SOM on the first packet only"
        );
        body.extend_from_slice(&packet[MCTP_HEADER_LEN..]);
        if flags & 0x40 != 0 {
            return (flags & 0x07, flags & 0x08 != 0, body);
        }
    }
}

/// The hardware model, its I3C socket and the MCU log of one run.
struct Requester<M: McuHwModel> {
    hw: M,
    stream: BufferedStream,
    log: String,
    target_addr: u8,
    /// The MCTP tag of the next request.
    tag: u8,
    /// The requests and responses from the last `GET_VERSION` request on.
    /// An exchange whose response is an error is left out.
    transcript: Vec<u8>,
}

impl<M: McuHwModel> Requester<M> {
    /// Send `payload` as an MCTP request of type `msg_type` and return the
    /// payload of the response, which must have the same type.
    fn exchange_message(&mut self, msg_type: u8, payload: &[u8]) -> Vec<u8> {
        let tag = self.tag;
        self.tag = (self.tag + 1) & 0x07;
        let mut body = vec![msg_type];
        body.extend_from_slice(payload);
        let packets = message_packets(&body, tag, true, TARGET_EID, HOST_EID);
        send_packets(
            &mut self.hw,
            &mut self.stream,
            &mut self.log,
            self.target_addr,
            packets,
        );
        let (reply_tag, tag_owner, reply) = read_message(
            &mut self.hw,
            &mut self.stream,
            &mut self.log,
            self.target_addr,
        );
        assert!(!tag_owner, "reply is a response (tag owner clear)");
        assert_eq!(reply_tag, tag, "reply tag");
        assert_eq!(reply[0] & 0x7f, msg_type, "message type");
        reply[1..].to_vec()
    }

    /// Send one SPDM request and return the SPDM response. Record both in
    /// the transcript, unless the response is an error.
    fn exchange(&mut self, request: &[u8]) -> Vec<u8> {
        let response = self.exchange_message(SPDM_MSG_TYPE, request);
        println!(
            "spdm host: request {:02x?} -> response {:02x?}",
            request, response
        );
        if response[1] != ERROR {
            self.transcript.extend_from_slice(request);
            self.transcript.extend_from_slice(&response);
        }
        response
    }

    /// Send one SPDM request, in a secured message with `keys` if there are
    /// any, and return the SPDM response.
    fn exchange_in(&mut self, keys: Option<&mut SessionKeys>, request: &[u8]) -> Vec<u8> {
        match keys {
            Some(keys) => self.exchange_secured(keys, request),
            None => self.exchange(request),
        }
    }

    /// Send one SPDM request in a secured message with `keys` and return
    /// the SPDM response, which the responder sends in a secured message.
    fn exchange_secured(&mut self, keys: &mut SessionKeys, request: &[u8]) -> Vec<u8> {
        let message = keys.seal(request);
        let reply = self.exchange_message(SECURED_MSG_TYPE, &message);
        let response = keys.open(&reply);
        println!(
            "spdm host: secured request {:02x?} -> response {:02x?}",
            request, response
        );
        response
    }

    /// Send `GET_CAPABILITIES`, then `NEGOTIATE_ALGORITHMS`. Return the two
    /// responses.
    fn negotiate(&mut self) -> (Vec<u8>, Vec<u8>) {
        // GET_CAPABILITIES of SPDM 1.2:
        // [version][code][param1][param2][reserved][CTExponent][reserved x2]
        // [Flags x4][DataTransferSize x4][MaxSPDMmsgSize x4]
        let mut request = vec![SPDM_12, GET_CAPABILITIES, 0, 0, 0, 0, 0, 0];
        let flags = ENCRYPT_CAP | MAC_CAP | KEY_EX_CAP | CHUNK_CAP;
        request.extend_from_slice(&flags.to_le_bytes());
        request.extend_from_slice(&MAX_LARGE_SPDM_MESSAGE.to_le_bytes());
        request.extend_from_slice(&MAX_LARGE_SPDM_MESSAGE.to_le_bytes());
        let capabilities = self.exchange(&request);
        assert_eq!(
            &capabilities[..2],
            [SPDM_12, CAPABILITIES],
            "CAPABILITIES header"
        );

        // NEGOTIATE_ALGORITHMS of SPDM 1.2 with the three algorithm
        // structures of a session:
        // [version][code][param1 = structures][param2][Length x2]
        // [MeasurementSpecification][OtherParamsSupport][BaseAsymAlgo x4]
        // [BaseHashAlgo x4][reserved x12][ExtAsymCount][ExtHashCount]
        // [reserved x2][structures]
        let mut request = vec![SPDM_12, NEGOTIATE_ALGORITHMS, 3, 0, 44, 0, 0x01, 0];
        request.extend_from_slice(&ECDSA_P384.to_le_bytes());
        request.extend_from_slice(&SHA_384.to_le_bytes());
        request.extend_from_slice(&[0; 16]);
        request.extend_from_slice(&SESSION_ALGORITHMS);
        assert_eq!(request.len(), 44);
        let algorithms = self.exchange(&request);
        assert_eq!(&algorithms[..2], [SPDM_12, ALGORITHMS], "ALGORITHMS header");
        (capabilities, algorithms)
    }

    /// Send one SPDM request, in a secured message with `keys` if there are
    /// any, and return the SPDM response. If the responder answers that the
    /// response is large, read the response with `CHUNK_GET` requests and
    /// return the size of each chunk with it. The list of sizes is empty for
    /// a response that is not large.
    fn exchange_large(
        &mut self,
        mut keys: Option<&mut SessionKeys>,
        request: &[u8],
    ) -> (Vec<u8>, Vec<usize>) {
        let response = self.exchange_in(keys.as_deref_mut(), request);
        if response[1] != ERROR || response[2] != LARGE_RESPONSE {
            return (response, Vec::new());
        }
        // ERROR for a large response:
        // [version][code][error code][error data][handle]
        assert_eq!(response.len(), 5, "ERROR length for a large response");
        assert_eq!(response[3], 0, "error data for a large response");
        let handle = response[4];

        let mut large = Vec::new();
        let mut sizes = Vec::new();
        let mut size = 0;
        for sequence in 0u16.. {
            // CHUNK_GET: [version][code][param1][handle][ChunkSeqNo x2]
            let mut request = vec![SPDM_12, CHUNK_GET, 0, handle];
            request.extend_from_slice(&sequence.to_le_bytes());
            let response = self.exchange_in(keys.as_deref_mut(), &request);
            // CHUNK_RESPONSE: [version][code][param1 = attributes][handle]
            // [ChunkSeqNo x2][reserved x2][ChunkSize x4]
            // [LargeMessageSize x4, in the first chunk only][chunk]
            assert_eq!(
                &response[..2],
                [SPDM_12, CHUNK_RESPONSE],
                "CHUNK_RESPONSE header"
            );
            assert_eq!(response[3], handle, "CHUNK_RESPONSE handle");
            assert_eq!(u16_at(&response, 4), sequence, "ChunkSeqNo");
            let chunk = if sequence == 0 {
                size = u32_at(&response, 12) as usize;
                &response[16..]
            } else {
                &response[12..]
            };
            assert_eq!(u32_at(&response, 8) as usize, chunk.len(), "ChunkSize");
            large.extend_from_slice(chunk);
            sizes.push(chunk.len());
            // Bit 0 of the attributes marks the last chunk.
            let last = response[2] & 1 == 1;
            assert_eq!(last, large.len() == size, "last chunk attribute");
            if last {
                return (large, sizes);
            }
            assert!(large.len() < size, "chunks are longer than the response");
        }
        unreachable!("the responder sent 65536 chunks");
    }

    /// Send `GET_VERSION` and return the versions that the responder supports,
    /// each as one byte (major in the high four bits, minor in the low four).
    fn get_version(&mut self) -> Vec<u8> {
        self.transcript.clear();
        let response = self.exchange(&[SPDM_10, GET_VERSION, 0, 0]);
        assert_eq!(&response[..2], [SPDM_10, VERSION], "VERSION header");
        // [version][code][param1][param2][reserved][count][entries...]
        let count = usize::from(response[5]);
        assert_eq!(response.len(), 6 + 2 * count, "VERSION length");
        // Each entry is 16 bits, little-endian. The high byte has the major
        // version in its high four bits and the minor in its low four.
        response[6..].chunks(2).map(|entry| entry[1]).collect()
    }

    /// Read the certificate chain of `slot` with `GET_CERTIFICATE` requests
    /// and return it in the SPDM format: the header, the root hash and the
    /// certificates.
    fn get_certificate_chain(&mut self, slot: u8) -> Vec<u8> {
        let mut chain = Vec::new();
        loop {
            // [version][code][slot][param2][Offset x2][Length x2]
            let offset = u16::try_from(chain.len()).expect("chain offset fits in 16 bits");
            let mut request = vec![SPDM_12, GET_CERTIFICATE, slot, 0];
            request.extend_from_slice(&offset.to_le_bytes());
            request.extend_from_slice(&CERTIFICATE_PORTION.to_le_bytes());
            let response = self.exchange(&request);
            // [version][code][slot][param2][PortionLength x2]
            // [RemainderLength x2][portion...]
            assert_eq!(&response[..2], [SPDM_12, CERTIFICATE], "CERTIFICATE header");
            assert_eq!(response[2], slot, "CERTIFICATE slot");
            let portion = usize::from(u16_at(&response, 4));
            let remainder = u16_at(&response, 6);
            assert_eq!(response.len(), 8 + portion, "CERTIFICATE length");
            assert!(portion > 0, "CERTIFICATE portion is empty");
            assert!(
                portion == usize::from(CERTIFICATE_PORTION) || remainder == 0,
                "CERTIFICATE portion is short before the end of the chain"
            );
            chain.extend_from_slice(&response[8..]);
            if remainder == 0 {
                return chain;
            }
        }
    }
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

/// Split `der`, a concatenation of DER-encoded certificates, into the
/// certificates. Each must be a SEQUENCE with a two-byte length.
fn certificates(mut der: &[u8]) -> Vec<&[u8]> {
    let mut certificates = Vec::new();
    while !der.is_empty() {
        assert_eq!(
            &der[..2],
            [0x30, 0x82],
            "certificate starts with a SEQUENCE and a two-byte length"
        );
        let len = 4 + usize::from(u16::from_be_bytes([der[2], der[3]]));
        assert!(len <= der.len(), "certificate ends after the chain");
        let (certificate, rest) = der.split_at(len);
        certificates.push(certificate);
        der = rest;
    }
    certificates
}

/// An X.509 certificate that encodes to the bytes it was decoded from.
///
/// Caliptra encodes validity dates before 2050 as GeneralizedTime. The
/// default profile of x509-cert encodes them as UTCTime, as RFC 5280
/// requires, so its encoding of a certificate differs from the bytes that
/// the issuer signed.
type Certificate = CertificateInner<Raw>;

/// Return whether `signature` is a valid ECDSA P-384 signature of `digest`
/// for the public key of `certificate`.
fn verify_digest(certificate: &Certificate, digest: &[u8], signature: &Signature) -> bool {
    let public_key = certificate
        .tbs_certificate()
        .subject_public_key_info()
        .subject_public_key
        .raw_bytes();
    let key = VerifyingKey::from_sec1_bytes(public_key).expect("public key is a P-384 point");
    key.verify_prehash(digest, signature).is_ok()
}

/// Return whether `signature` is a valid ECDSA P-384 signature of the
/// SHA-384 hash of `message` for the public key of `certificate`.
fn verify(certificate: &Certificate, message: &[u8], signature: &Signature) -> bool {
    verify_digest(certificate, &Sha384::digest(message), signature)
}

/// The message that an SPDM 1.2 responder signs for a response: the prefix
/// that ends with `context`, then the hash of `transcript`.
fn signed_message(context: &[u8], transcript: &[u8]) -> Vec<u8> {
    let mut message = SIGNING_VERSION.repeat(4);
    message.resize(SIGNING_PREFIX_LEN - context.len(), 0);
    message.extend_from_slice(context);
    message.extend_from_slice(&Sha384::digest(transcript));
    message
}

/// HMAC-SHA-384 of `data` with `key`.
fn hmac(key: &[u8], data: &[u8]) -> [u8; HASH_LEN] {
    // The block of SHA-384 is 128 bytes. A longer key is hashed first.
    let mut block = [0u8; 128];
    if key.len() > block.len() {
        block[..HASH_LEN].copy_from_slice(&Sha384::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let inner = Sha384::new()
        .chain_update(block.map(|byte| byte ^ 0x36))
        .chain_update(data)
        .finalize();
    Sha384::new()
        .chain_update(block.map(|byte| byte ^ 0x5c))
        .chain_update(inner)
        .finalize()
        .into()
}

/// HKDF-Expand with SHA-384 for an output of at most one hash: `len` bytes
/// from `secret` and `info`.
fn hkdf_expand(secret: &[u8], info: &[u8], len: usize) -> Vec<u8> {
    assert!(len <= HASH_LEN, "one block of HKDF output");
    hmac(secret, &[info, &[1]].concat())[..len].to_vec()
}

/// A secret of the key schedule of SPDM 1.2: HKDF-Expand of `secret` with
/// the `BinConcat` of the length `len`, the version string, `label` and
/// `context`.
fn derive(secret: &[u8], label: &[u8], context: &[u8], len: usize) -> Vec<u8> {
    let length = (len as u16).to_le_bytes();
    let info = [&length[..], KEY_SCHEDULE_VERSION, label, context].concat();
    hkdf_expand(secret, &info, len)
}

/// The AES-256-GCM cipher and the IV for message number `sequence` of the
/// major secret `secret`. The sequence number is XORed, little-endian, into
/// the first bytes of the IV.
fn cipher_and_iv(secret: &[u8], sequence: u64) -> (Aes256Gcm, [u8; 12]) {
    let key = derive(secret, b"key", &[], 32);
    let mut iv: [u8; 12] = derive(secret, b"iv", &[], 12).try_into().unwrap();
    for (byte, sequence_byte) in iv.iter_mut().zip(sequence.to_le_bytes()) {
        *byte ^= sequence_byte;
    }
    (Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key)), iv)
}

/// The requester's keys for one phase of a session: the major secret and the
/// sequence number of each direction.
struct SessionKeys {
    /// The session ID as it is sent: `ReqSessionID`, then `RspSessionID`.
    id: [u8; 4],
    request_secret: Vec<u8>,
    response_secret: Vec<u8>,
    request_sequence: u64,
    response_sequence: u64,
}

impl SessionKeys {
    fn new(id: [u8; 4], request_secret: Vec<u8>, response_secret: Vec<u8>) -> Self {
        Self {
            id,
            request_secret,
            response_secret,
            request_sequence: 0,
            response_sequence: 0,
        }
    }

    /// The secured message for the SPDM request `request`:
    /// [session ID x4][sequence number x2][length x2][ciphertext][tag x16].
    /// The plaintext is [application data length x2][SPDM_MSG_TYPE][request].
    /// The additional data is the header.
    fn seal(&mut self, request: &[u8]) -> Vec<u8> {
        let mut plaintext = ((request.len() + 1) as u16).to_le_bytes().to_vec();
        plaintext.push(SPDM_MSG_TYPE);
        plaintext.extend_from_slice(request);
        let mut message = self.id.to_vec();
        message.extend_from_slice(&(self.request_sequence as u16).to_le_bytes());
        message.extend_from_slice(&((plaintext.len() + TAG_LEN) as u16).to_le_bytes());
        let (cipher, iv) = cipher_and_iv(&self.request_secret, self.request_sequence);
        self.request_sequence += 1;
        let payload = Payload {
            msg: &plaintext,
            aad: &message,
        };
        // The ciphertext, then the tag.
        let ciphertext = cipher
            .encrypt(Nonce::from_slice(&iv), payload)
            .expect("request encrypts");
        message.extend_from_slice(&ciphertext);
        message
    }

    /// The SPDM response in the secured message `message`. Panics if the
    /// message is malformed or is not authentic for the next sequence
    /// number.
    fn open(&mut self, message: &[u8]) -> Vec<u8> {
        assert!(
            message.len() >= SECURED_HEADER_LEN + TAG_LEN,
            "secured message too short: {message:02x?}"
        );
        let (header, ciphertext) = message.split_at(SECURED_HEADER_LEN);
        assert_eq!(header[..4], self.id, "session ID");
        assert_eq!(
            u16_at(header, 4),
            self.response_sequence as u16,
            "sequence number"
        );
        assert_eq!(
            usize::from(u16_at(header, 6)),
            ciphertext.len(),
            "length of the secured message"
        );
        let (cipher, iv) = cipher_and_iv(&self.response_secret, self.response_sequence);
        self.response_sequence += 1;
        let payload = Payload {
            msg: ciphertext,
            aad: header,
        };
        let plaintext = cipher
            .decrypt(Nonce::from_slice(&iv), payload)
            .expect("secured message is authentic");
        assert_eq!(
            usize::from(u16_at(&plaintext, 0)),
            plaintext.len() - 2,
            "application data length"
        );
        assert_eq!(
            plaintext[2], SPDM_MSG_TYPE,
            "MCTP message type of the response"
        );
        plaintext[3..].to_vec()
    }
}

#[test]
fn spdm_measurements_host_test() {
    // A free port for the model's I3C socket.
    let i3c_port = TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();

    let files = BootFiles::from_env();
    let mut params = files.init_params();
    params.i3c_port = Some(i3c_port);
    let mut hw = caliptra_mcu_hw_model::new(params).expect("hardware model failed to boot");

    hw.start_i3c_controller();

    let port = hw.i3c_port().unwrap();
    let target_addr = hw.i3c_address().unwrap();

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let stream = TcpStream::connect(addr).expect("failed to connect to the I3C socket");
    let mut requester = Requester {
        hw,
        stream: BufferedStream::new(stream),
        log: String::new(),
        target_addr,
        tag: 0,
        transcript: Vec::new(),
    };

    // The listener must be armed before the request arrives.
    wait_for_log(&mut requester.hw, &mut requester.log, READY);

    let versions = requester.get_version();
    assert!(versions.contains(&SPDM_12), "responder supports SPDM 1.2");

    let (response, algorithms) = requester.negotiate();
    // CAPABILITIES: [version][code][param1][param2][reserved][CTExponent]
    // [reserved x2][Flags x4][DataTransferSize x4][MaxSPDMmsgSize x4]
    assert_eq!(response.len(), 20, "CAPABILITIES length");
    assert_eq!(
        u32_at(&response, 8),
        CERT_CAP
            | CHAL_CAP
            | MEAS_CAP_SIGNED
            | ENCRYPT_CAP
            | MAC_CAP
            | KEY_EX_CAP
            | CHUNK_CAP
            | ALIAS_CERT_CAP,
        "responder capability flags"
    );
    assert_eq!(
        u32_at(&response, 12),
        MAX_SESSION_SPDM_MESSAGE,
        "DataTransferSize"
    );
    // The responder accepts no request in chunks.
    assert_eq!(
        u32_at(&response, 16),
        MAX_SESSION_SPDM_MESSAGE,
        "MaxSPDMmsgSize"
    );

    let response = algorithms;
    // ALGORITHMS:
    // [version][code][param1 = structures][param2][Length x2]
    // [MeasurementSpecificationSel][OtherParamsSelection]
    // [MeasurementHashAlgo x4][BaseAsymSel x4][BaseHashSel x4][reserved x12]
    // [ExtAsymSelCount][ExtHashSelCount][reserved x2][structures]
    assert_eq!(
        usize::from(u16::from_le_bytes([response[4], response[5]])),
        response.len(),
        "ALGORITHMS length"
    );
    assert_eq!(
        response[6], DMTF_MEASUREMENT_SPEC,
        "MeasurementSpecificationSel"
    );
    assert_eq!(
        u32_at(&response, 8),
        MEASUREMENT_HASH_SHA_384,
        "MeasurementHashAlgo"
    );
    assert_eq!(u32_at(&response, 12), ECDSA_P384, "BaseAsymSel");
    assert_eq!(u32_at(&response, 16), SHA_384, "BaseHashSel");
    assert_eq!(response[2], 3, "algorithm structures");
    assert_eq!(response[36..], SESSION_ALGORITHMS, "session algorithms");
    // The signature of `MEASUREMENTS` covers these three exchanges.
    let vca = requester.transcript.clone();

    // DIGESTS: [version][code][param1][param2 = slot mask][digest per slot]
    let response = requester.exchange(&[SPDM_12, GET_DIGESTS, 0, 0]);
    assert_eq!(&response[..2], [SPDM_12, DIGESTS], "DIGESTS header");
    assert_eq!(response[3], 0x01, "only slot 0 has a chain");
    assert_eq!(response.len(), 4 + HASH_LEN, "DIGESTS length");
    let digest = &response[4..];

    // The chain: [Length x2][reserved x2][root hash][certificates...]
    let chain = requester.get_certificate_chain(0);
    println!("spdm host: certificate chain of {} bytes", chain.len());
    assert_eq!(
        usize::from(u16_at(&chain, 0)),
        chain.len(),
        "length in the chain header"
    );
    assert_eq!(u16_at(&chain, 2), 0, "reserved field of the chain header");
    let (root_hash, der) = chain[CHAIN_HEADER_LEN..].split_at(HASH_LEN);
    let certificates = certificates(der);
    for certificate in &certificates {
        println!("spdm host: certificate of {} bytes", certificate.len());
    }
    assert_eq!(certificates.len(), CHAIN_CERTIFICATES, "certificates");
    assert_eq!(
        root_hash,
        Sha384::digest(certificates[0]).as_slice(),
        "root hash is the hash of the first certificate"
    );
    assert_eq!(
        digest,
        Sha384::digest(&chain).as_slice(),
        "digest is the hash of the chain"
    );

    // Each certificate after the first names the subject of the certificate
    // before it as its issuer and is signed by that certificate's key.
    let certificates: Vec<Certificate> = certificates
        .iter()
        .map(|der| Certificate::from_der(der).expect("certificate is X.509"))
        .collect();
    for pair in certificates.windows(2) {
        let (issuer, subject) = (&pair[0], &pair[1]);
        assert_eq!(
            subject.tbs_certificate().issuer(),
            issuer.tbs_certificate().subject(),
            "issuer is the subject of the certificate before it"
        );
        let signed = subject
            .tbs_certificate()
            .to_der()
            .expect("signed part of the certificate encodes");
        let signature = Signature::from_der(subject.signature().raw_bytes())
            .expect("certificate has an ECDSA P-384 signature");
        assert!(
            verify(issuer, &signed, &signature),
            "certificate is signed by the key of the certificate before it"
        );
    }
    let leaf = certificates.last().unwrap();

    // CHALLENGE: [version][code][slot][measurement summary hash type]
    // [nonce x32]. The test does not need a random nonce.
    let nonce = [0x5a; NONCE_LEN];
    let mut request = vec![SPDM_12, CHALLENGE, 0, 0];
    request.extend_from_slice(&nonce);
    let response = requester.exchange(&request);
    // CHALLENGE_AUTH: [version][code][param1 = slot][param2 = slot mask]
    // [CertChainHash x48][Nonce x32][OpaqueDataLength x2][Signature x96].
    // It has no measurement summary hash, because the request asked for
    // none.
    assert_eq!(
        &response[..2],
        [SPDM_12, CHALLENGE_AUTH],
        "CHALLENGE_AUTH header"
    );
    assert_eq!(
        response.len(),
        4 + HASH_LEN + NONCE_LEN + 2 + SIGNATURE_LEN,
        "CHALLENGE_AUTH length"
    );
    assert_eq!(response[2] & 0x0f, 0, "CHALLENGE_AUTH slot");
    assert_eq!(response[3], 0x01, "CHALLENGE_AUTH slot mask");
    assert_eq!(
        &response[4..4 + HASH_LEN],
        digest,
        "CertChainHash is the digest of the chain"
    );
    let responder_nonce = &response[4 + HASH_LEN..4 + HASH_LEN + NONCE_LEN];
    assert_ne!(responder_nonce, [0; NONCE_LEN], "responder nonce");
    assert_ne!(responder_nonce, nonce, "responder nonce");
    assert_eq!(
        u16_at(&response, 4 + HASH_LEN + NONCE_LEN),
        0,
        "OpaqueDataLength"
    );
    let signature = Signature::from_slice(&response[response.len() - SIGNATURE_LEN..])
        .expect("CHALLENGE_AUTH has an ECDSA P-384 signature");

    // The responder signs a prefix, then the hash of every request and
    // response of the connection up to the signature.
    let signed_len = requester.transcript.len() - SIGNATURE_LEN;
    let message = signed_message(CHALLENGE_AUTH_CONTEXT, &requester.transcript[..signed_len]);
    assert!(
        verify(leaf, &message, &signature),
        "CHALLENGE_AUTH is signed by the key of the leaf certificate"
    );
    // The signature does not verify when the last byte of the transcript
    // differs.
    let mut other = requester.transcript[..signed_len].to_vec();
    other[signed_len - 1] ^= 1;
    assert!(
        !verify(
            leaf,
            &signed_message(CHALLENGE_AUTH_CONTEXT, &other),
            &signature
        ),
        "signature does not verify for another transcript"
    );

    // GET_MEASUREMENTS: [version][code][param1 = attributes]
    // [param2 = operation]. Operation 0 asks for the number of measurements.
    let count_request = [SPDM_12, GET_MEASUREMENTS, 0, 0];
    let count_response = requester.exchange(&count_request);
    // MEASUREMENTS: [version][code][param1][param2][NumberOfBlocks]
    // [MeasurementRecordLength x3][MeasurementRecord][Nonce x32]
    // [OpaqueDataLength x2][Signature x96, if the request asked for one]
    assert_eq!(
        &count_response[..2],
        [SPDM_12, MEASUREMENTS],
        "MEASUREMENTS header"
    );
    assert_eq!(count_response[2], 1, "number of measurements");
    assert_eq!(count_response[4..8], [0; 4], "MEASUREMENTS has no record");
    assert_eq!(
        count_response.len(),
        8 + NONCE_LEN + 2,
        "MEASUREMENTS length"
    );

    // Bit 0 of the attributes asks for a signature. Operation 0xff asks for
    // every measurement. A request for a signature ends with
    // [Nonce x32][SlotIDParam].
    let mut request = vec![SPDM_12, GET_MEASUREMENTS, 0x01, 0xff];
    request.extend_from_slice(&nonce);
    request.push(0);
    let (response, chunks) = requester.exchange_large(None, &request);
    println!(
        "spdm host: MEASUREMENTS of {} bytes in chunks of {:?} bytes",
        response.len(),
        chunks
    );
    assert!(chunks.len() > 1, "MEASUREMENTS is sent in chunks");
    assert_eq!(
        FIRST_CHUNK_HEADER_LEN + chunks[0],
        MAX_MCTP_MESSAGE,
        "first CHUNK_RESPONSE length"
    );
    assert_eq!(
        &response[..2],
        [SPDM_12, MEASUREMENTS],
        "MEASUREMENTS header"
    );
    assert_eq!(response[3] & 0x0f, 0, "MEASUREMENTS slot");
    assert_eq!(response[4], 1, "NumberOfBlocks");
    let record_len = MEASUREMENT_BLOCK_HEADER_LEN + QUOTE_LEN;
    assert_eq!(
        u32_at(&response, 4) >> 8,
        record_len as u32,
        "MeasurementRecordLength"
    );
    assert_eq!(
        response.len(),
        8 + record_len + NONCE_LEN + 2 + SIGNATURE_LEN,
        "MEASUREMENTS length"
    );
    // The measurement block: [Index][MeasurementSpecification]
    // [MeasurementSize x2][value type][value size x2][value]
    let (block, rest) = response[8..].split_at(record_len);
    assert_eq!(block[0], MEASUREMENT_INDEX, "measurement index");
    assert_eq!(block[1], DMTF_MEASUREMENT_SPEC, "MeasurementSpecification");
    assert_eq!(
        usize::from(u16_at(block, 2)),
        3 + QUOTE_LEN,
        "MeasurementSize"
    );
    assert_eq!(block[4], MEASUREMENT_VALUE_TYPE, "measurement value type");
    assert_eq!(
        usize::from(u16_at(block, 5)),
        QUOTE_LEN,
        "measurement value size"
    );
    let quote = &block[MEASUREMENT_BLOCK_HEADER_LEN..];
    let responder_nonce = &rest[..NONCE_LEN];
    assert_ne!(responder_nonce, [0; NONCE_LEN], "responder nonce");
    assert_ne!(responder_nonce, nonce, "responder nonce");
    assert_eq!(u16_at(rest, NONCE_LEN), 0, "OpaqueDataLength");
    let signature = Signature::from_slice(&rest[NONCE_LEN + 2..])
        .expect("MEASUREMENTS has an ECDSA P-384 signature");

    // The responder signs a prefix, then the hash of the three exchanges
    // that negotiate the connection and of every `GET_MEASUREMENTS` request
    // and `MEASUREMENTS` response since the last request of another kind,
    // up to the signature. The `ERROR` response, the `CHUNK_GET` requests
    // and the headers of their responses are not part of it.
    let mut transcript = vca.clone();
    transcript.extend_from_slice(&count_request);
    transcript.extend_from_slice(&count_response);
    transcript.extend_from_slice(&request);
    transcript.extend_from_slice(&response[..response.len() - SIGNATURE_LEN]);
    assert!(
        verify(
            leaf,
            &signed_message(MEASUREMENTS_CONTEXT, &transcript),
            &signature
        ),
        "MEASUREMENTS is signed by the key of the leaf certificate"
    );
    assert!(
        !verify(
            leaf,
            &signed_message(MEASUREMENTS_CONTEXT, &transcript[..transcript.len() - 1]),
            &signature
        ),
        "signature does not verify for another transcript"
    );

    // The quote: [PCRs x1536][nonce x32][reset counters x128][digest x48]
    // [signature x96]. The digest is the first 48 bytes of the SHA-512 hash
    // of the PCRs and the nonce. The FMC alias key, the key of the second
    // certificate of the chain, signs the digest.
    let (pcrs, rest) = quote.split_at(PCR_COUNT * PCR_LEN);
    let (quote_nonce, rest) = rest.split_at(NONCE_LEN);
    let (quote_digest, quote_signature) = rest[PCR_COUNT * 4..].split_at(48);
    assert!(pcrs.iter().any(|byte| *byte != 0), "a PCR is not zero");
    // The FPGA hashes the 4-byte words of the nonce from the last to the
    // first. The emulator hashes the words in their order, with the bytes
    // of each word reversed.
    let hashed_nonce: Vec<u8> = if std::env::var("CALIPTRA_INTERFACE").as_deref() == Ok("fpga") {
        quote_nonce.rchunks(4).flatten().copied().collect()
    } else {
        quote_nonce
            .chunks(4)
            .flat_map(|word| word.iter().rev())
            .copied()
            .collect()
    };
    assert_eq!(
        quote_digest,
        &Sha512::digest([pcrs, &hashed_nonce].concat())[..48],
        "digest of the quote"
    );
    let quote_signature =
        Signature::from_slice(quote_signature).expect("quote has an ECDSA P-384 signature");
    let fmc_alias = &certificates[1];
    assert!(
        verify_digest(fmc_alias, quote_digest, &quote_signature),
        "quote is signed by the FMC alias key"
    );
    assert!(
        !verify_digest(leaf, quote_digest, &quote_signature),
        "quote is not signed by the key of the leaf certificate"
    );

    // The responder has no chunk left to send.
    let response = requester.exchange(&[SPDM_12, CHUNK_GET, 0, 0, 0, 0]);
    assert_eq!(&response[..2], [SPDM_12, ERROR], "ERROR header");
    assert_eq!(response[2], UNEXPECTED_REQUEST, "error code");

    // KEY_EXCHANGE: [version][code][measurement summary hash type][slot]
    // [ReqSessionID x2][SessionPolicy][reserved][RandomData x32]
    // [ExchangeData x96][OpaqueDataLength x2]. The exchange data is the
    // requester's ECDH public key.
    let private_key =
        p384::SecretKey::from_slice(&ECDH_PRIVATE_KEY).expect("private key is a P-384 scalar");
    let public_key = private_key.public_key().to_sec1_point(false);
    // The uncompressed point: [0x04][x x48][y x48].
    let public_key = public_key.as_bytes();
    assert_eq!(public_key.len(), 1 + EXCHANGE_DATA_LEN);
    let mut request = vec![SPDM_12, KEY_EXCHANGE, 0, 0];
    request.extend_from_slice(&REQ_SESSION_ID.to_le_bytes());
    request.extend_from_slice(&[0, 0]);
    request.extend_from_slice(&nonce);
    request.extend_from_slice(&public_key[1..]);
    request.extend_from_slice(&[0, 0]);
    let response = requester.exchange(&request);
    // KEY_EXCHANGE_RSP: [version][code][HeartbeatPeriod][reserved]
    // [RspSessionID x2][MutAuthRequested][SlotIDParam][RandomData x32]
    // [ExchangeData x96][OpaqueDataLength x2][Signature x96]
    // [ResponderVerifyData x48]. It has no measurement summary hash,
    // because the request asked for none.
    assert_eq!(
        &response[..2],
        [SPDM_12, KEY_EXCHANGE_RSP],
        "KEY_EXCHANGE_RSP header"
    );
    let signature_start = 8 + NONCE_LEN + EXCHANGE_DATA_LEN + 2;
    assert_eq!(
        response.len(),
        signature_start + SIGNATURE_LEN + HASH_LEN,
        "KEY_EXCHANGE_RSP length"
    );
    assert_eq!(response[2], 0, "HeartbeatPeriod");
    assert_eq!(response[6], 0, "MutAuthRequested");
    let responder_random = &response[8..8 + NONCE_LEN];
    assert_ne!(responder_random, [0; NONCE_LEN], "responder RandomData");
    assert_ne!(responder_random, nonce, "responder RandomData");
    let responder_key = &response[8 + NONCE_LEN..8 + NONCE_LEN + EXCHANGE_DATA_LEN];
    assert_eq!(
        u16_at(&response, signature_start - 2),
        0,
        "OpaqueDataLength"
    );
    let (signature, verify_data) = response[signature_start..].split_at(SIGNATURE_LEN);
    let session_id: [u8; 4] = [request[4], request[5], response[4], response[5]];

    // The transcript of the session: the three exchanges that negotiate the
    // connection, the digest of the certificate chain, `KEY_EXCHANGE` and
    // `KEY_EXCHANGE_RSP`. The responder signs a prefix, then the hash of the
    // transcript up to the signature.
    let mut transcript = vca.clone();
    transcript.extend_from_slice(digest);
    transcript.extend_from_slice(&request);
    transcript.extend_from_slice(&response[..signature_start]);
    assert!(
        verify(
            leaf,
            &signed_message(KEY_EXCHANGE_RSP_CONTEXT, &transcript),
            &Signature::from_slice(signature)
                .expect("KEY_EXCHANGE_RSP has an ECDSA P-384 signature")
        ),
        "KEY_EXCHANGE_RSP is signed by the key of the leaf certificate"
    );
    transcript.extend_from_slice(signature);
    let th1 = Sha384::digest(&transcript);

    // The shared secret is the x coordinate of the product of the
    // responder's public key and the requester's private key.
    let responder_key = p384::PublicKey::from_sec1_bytes(&[&[0x04], responder_key].concat())
        .expect("responder ExchangeData is a P-384 point");
    let shared_secret = (responder_key.to_projective() * *private_key.to_nonzero_scalar())
        .to_affine()
        .x();

    // The handshake secrets of the key schedule of SPDM. HKDF-Extract is the
    // HMAC of the input with the salt as the key.
    let handshake_secret = hmac(&[0; HASH_LEN], &shared_secret);
    let request_secret = derive(&handshake_secret, b"req hs data", &th1, HASH_LEN);
    let response_secret = derive(&handshake_secret, b"rsp hs data", &th1, HASH_LEN);
    let request_finished_key = derive(&request_secret, b"finished", &[], HASH_LEN);
    let response_finished_key = derive(&response_secret, b"finished", &[], HASH_LEN);
    assert_eq!(
        verify_data,
        hmac(&response_finished_key, &th1),
        "ResponderVerifyData"
    );
    transcript.extend_from_slice(verify_data);
    let mut handshake_keys = SessionKeys::new(session_id, request_secret, response_secret);

    // FINISH: [version][code][param1 = signature included][param2 = slot]
    // [RequesterVerifyData x48]. The verify data is the HMAC of the hash of
    // the transcript up to it. FINISH_RSP: [version][code][param1][param2].
    // Both are in secured messages with the handshake secrets.
    let mut request = vec![SPDM_12, FINISH, 0, 0];
    transcript.extend_from_slice(&request);
    let requester_verify_data = hmac(&request_finished_key, &Sha384::digest(&transcript));
    request.extend_from_slice(&requester_verify_data);
    transcript.extend_from_slice(&requester_verify_data);
    let response = requester.exchange_secured(&mut handshake_keys, &request);
    assert_eq!(response, [SPDM_12, FINISH_RSP, 0, 0], "FINISH_RSP");
    transcript.extend_from_slice(&response);
    let th2 = Sha384::digest(&transcript);

    // The data secrets, for the messages after FINISH_RSP.
    let salt = derive(&handshake_secret, b"derived", &[], HASH_LEN);
    let master_secret = hmac(&salt, &[0; HASH_LEN]);
    let mut data_keys = SessionKeys::new(
        session_id,
        derive(&master_secret, b"req app data", &th2, HASH_LEN),
        derive(&master_secret, b"rsp app data", &th2, HASH_LEN),
    );

    // The responder answers a request in the session.
    let session_count_response = requester.exchange_secured(&mut data_keys, &count_request);
    assert_eq!(
        &session_count_response[..2],
        [SPDM_12, MEASUREMENTS],
        "MEASUREMENTS header"
    );
    assert_eq!(session_count_response[2], 1, "number of measurements");

    // The signed `MEASUREMENTS` response is longer than `DataTransferSize`,
    // so the responder sends it in chunks, each in a secured message. The
    // signature covers the three exchanges that negotiate the connection and
    // the `GET_MEASUREMENTS` exchanges of the session.
    let mut request = vec![SPDM_12, GET_MEASUREMENTS, 0x01, 0xff];
    request.extend_from_slice(&nonce);
    request.push(0);
    let (response, chunks) = requester.exchange_large(Some(&mut data_keys), &request);
    println!(
        "spdm host: MEASUREMENTS of {} bytes in a session in chunks of {:?} bytes",
        response.len(),
        chunks
    );
    assert!(chunks.len() > 1, "MEASUREMENTS is sent in chunks");
    assert_eq!(
        FIRST_CHUNK_HEADER_LEN + chunks[0],
        MAX_SESSION_SPDM_MESSAGE as usize,
        "first CHUNK_RESPONSE length in a session"
    );
    assert!(
        *chunks.last().unwrap() < SIGNATURE_LEN,
        "the last chunk starts inside the signature"
    );
    assert_eq!(
        &response[..2],
        [SPDM_12, MEASUREMENTS],
        "MEASUREMENTS header"
    );
    let signature_start = response.len() - SIGNATURE_LEN;
    let signature = Signature::from_slice(&response[signature_start..])
        .expect("MEASUREMENTS has an ECDSA P-384 signature");
    let mut measurement_transcript = vca.clone();
    measurement_transcript.extend_from_slice(&count_request);
    measurement_transcript.extend_from_slice(&session_count_response);
    measurement_transcript.extend_from_slice(&request);
    measurement_transcript.extend_from_slice(&response[..signature_start]);
    assert!(
        verify(
            leaf,
            &signed_message(MEASUREMENTS_CONTEXT, &measurement_transcript),
            &signature
        ),
        "MEASUREMENTS in the session is signed by the key of the leaf certificate"
    );

    // END_SESSION: [version][code][param1 = attributes][param2].
    // END_SESSION_ACK: [version][code][param1][param2].
    let response = requester.exchange_secured(&mut data_keys, &[SPDM_12, END_SESSION, 0, 0]);
    assert_eq!(
        response,
        [SPDM_12, END_SESSION_ACK, 0, 0],
        "END_SESSION_ACK"
    );

    // Slot 1 has no chain.
    let response = requester.exchange(&[SPDM_12, GET_CERTIFICATE, 1, 0, 0, 0, 0xff, 0xff]);
    assert_eq!(&response[..2], [SPDM_12, ERROR], "ERROR header");
    assert_eq!(response[2], INVALID_REQUEST, "error code");
    let mut request = vec![SPDM_12, CHALLENGE, 1, 0];
    request.extend_from_slice(&nonce);
    let response = requester.exchange(&request);
    assert_eq!(&response[..2], [SPDM_12, ERROR], "ERROR header");
    assert_eq!(response[2], INVALID_REQUEST, "error code");

    // The responder still answers after the errors.
    let versions = requester.get_version();
    assert!(versions.contains(&SPDM_12), "responder supports SPDM 1.2");
}
