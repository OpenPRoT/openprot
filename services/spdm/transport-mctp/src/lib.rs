// Licensed under the Apache-2.0 license
// SPDX-License-Identifier: Apache-2.0

//! MCTP bindings for the SPDM stack.
//!
//! SPDM messages travel as MCTP message type 0x05; fragmentation and
//! request/response correlation are handled by the MCTP layer. See [`pal`] for
//! the responder transport ([`pal::MctpPalTransport`]) and the requester
//! transport ([`pal::MctpRequesterTransport`]).

#![no_std]
#![warn(missing_docs)]

pub mod pal;
