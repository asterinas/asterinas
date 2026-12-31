// SPDX-License-Identifier: MPL-2.0

//! 5-byte `NOP` and `JMP rel32` instruction encoder for runtime control slots.

/// Canonical 5-byte x86-64 `NOP` (`0F 1F 44 00 00`).
pub(super) const CONTROL_NOP: [u8; super::CONTROL_SLOT_LEN] = [0x0f, 0x1f, 0x44, 0x00, 0x00];

const JUMP_OPCODE: u8 = 0xe9;

pub(super) fn encode_jump(slot_addr: usize, dest_addr: usize) -> [u8; super::CONTROL_SLOT_LEN] {
    let next_ip = slot_addr
        .checked_add(super::CONTROL_SLOT_LEN)
        .expect("code-patch slot address overflow");
    let displacement = i32::try_from(dest_addr as i128 - next_ip as i128)
        .expect("code-patch jump displacement out of i32 range");
    let mut bytes = [0u8; super::CONTROL_SLOT_LEN];
    bytes[0] = JUMP_OPCODE;
    bytes[1..].copy_from_slice(&displacement.to_le_bytes());
    bytes
}
