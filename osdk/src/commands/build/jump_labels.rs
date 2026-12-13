// SPDX-License-Identifier: MPL-2.0

//! Validate x86_64 jump labels before packaging a release kernel.
//!
//! Each record emitted by OSTD names a patch slot, a branch target, and a
//! log site. Check the linked addresses and decode the final instructions
//! while the unstripped ELF is still available to the build command.

use std::{error::Error, fs, path::Path};

use iced_x86::{Decoder, DecoderOptions, Instruction};
use object::{Architecture, Endianness, Object, ObjectSection, read::elf::ElfFile64};

// LogSite is repr(C) with two string slices, a u32 and an atomic byte,
// padded to an eight-byte boundary on x86_64.
const SITE_SIZE: u64 = 40;
const RECORD_SIZE: usize = 3 * size_of::<i32>();
const NOP5: [u8; 5] = [0x0f, 0x1f, 0x44, 0x00, 0x00];
const JMP_REL32: u8 = 0xe9;

pub(super) fn check_x86_jump_labels(path: &Path) -> Result<usize, Box<dyn Error>> {
    let data = fs::read(path)?;
    let elf = ElfFile64::<Endianness>::parse(data.as_slice())?;
    if elf.architecture() != Architecture::X86_64 || !elf.is_little_endian() {
        return Err("expected a little-endian ELF64 x86_64 kernel".into());
    }

    let Some(table) = elf.section_by_name(".code_patch_branches") else {
        return Ok(0);
    };
    let records = table.data()?;
    if records.len() as u64 != table.size() || !records.len().is_multiple_of(RECORD_SIZE) {
        return Err("malformed jump-label table".into());
    }
    if records.is_empty() {
        return Ok(0);
    }

    let text = elf.section_by_name(".text").ok_or("missing .text")?;
    let sites = elf
        .section_by_name(".log_sites")
        .ok_or("missing .log_sites")?;
    let code = text.data()?;
    let mut branches = Vec::with_capacity(records.len() / RECORD_SIZE);
    for (index, record) in records.chunks_exact(RECORD_SIZE).enumerate() {
        let [slot, target, key] = std::array::from_fn(|field| {
            let offset = field * size_of::<i32>();
            table
                .address()
                .checked_add((index * RECORD_SIZE + offset) as u64)?
                .checked_add_signed(read_rel32(&record[offset..]) as i64)
        });
        let (Some(slot), Some(target), Some(key)) = (slot, target, key) else {
            return Err(format!("entry {index}: relative address overflow").into());
        };
        let slot_offset = slot
            .checked_sub(text.address())
            .and_then(|offset| usize::try_from(offset).ok());
        let Some(bytes) = slot_offset.and_then(|offset| code.get(offset..)?.get(..NOP5.len()))
        else {
            return Err(format!("entry {index}: slot is outside .text").into());
        };
        if !in_section(target, text.address(), text.size()) {
            return Err(format!("entry {index}: target is outside .text").into());
        }
        if !in_section(key, sites.address(), sites.size())
            || !(key - sites.address()).is_multiple_of(SITE_SIZE)
            || !sites.size().is_multiple_of(SITE_SIZE)
        {
            return Err(format!("entry {index}: key does not identify a .log_sites entry").into());
        }
        // The first enable must fit even when the initial instruction is a NOP.
        let displacement =
            i32::try_from(i128::from(target) - i128::from(slot) - NOP5.len() as i128)
                .map_err(|_| format!("entry {index}: target out of rel32 range"))?;
        if bytes[0] == JMP_REL32 {
            if read_rel32(&bytes[1..]) != displacement {
                return Err(format!("entry {index}: JMP target does not match table").into());
            }
        } else if bytes != NOP5 {
            return Err(format!("entry {index}: expected NOP5 or JMP rel32 at {slot:#x}").into());
        }
        branches.push((slot, target));
    }

    validate_instructions(code, text.address(), &mut branches)?;
    Ok(branches.len())
}

// Check both ends of each branch against the same disassembly. Several
// branches may share a target, but a slot must have exactly one owner.
fn validate_instructions(
    code: &[u8],
    base: u64,
    branches: &mut [(u64, u64)],
) -> Result<(), Box<dyn Error>> {
    branches.sort_unstable();
    for pair in branches.windows(2) {
        if pair[1].0 - pair[0].0 < NOP5.len() as u64 {
            return Err(format!("overlapping patch slots at {:#x}", pair[1].0).into());
        }
    }

    let mut targets: Vec<_> = branches.iter().map(|&(_, target)| target).collect();
    targets.sort_unstable();
    targets.dedup();

    for &target in &targets {
        if branches
            .binary_search_by_key(&target, |&(slot, _)| slot)
            .is_ok()
        {
            return Err(format!("jump target is a patch slot at {target:#x}").into());
        }
    }

    // Linear disassembly checks the compiler-generated layout. It cannot
    // establish control flow for arbitrary overlapping x86 instructions.
    let mut decoder = Decoder::with_ip(64, code, base, DecoderOptions::NONE);
    let mut instruction = Instruction::default();
    let mut slots = branches.iter().map(|&(slot, _)| slot).peekable();
    let mut targets = targets.into_iter().peekable();
    while decoder.can_decode() && (slots.peek().is_some() || targets.peek().is_some()) {
        decoder.decode_out(&mut instruction);
        let ip = instruction.ip();
        if slots.peek() == Some(&ip) {
            if instruction.is_invalid() || instruction.len() != NOP5.len() {
                return Err(format!("invalid patch instruction at {ip:#x}").into());
            }
            slots.next();
        }
        if targets.peek() == Some(&ip) {
            if instruction.is_invalid() {
                return Err(format!("invalid jump target at {ip:#x}").into());
            }
            targets.next();
        }
    }
    if let Some(address) = slots.next().or_else(|| targets.next()) {
        return Err(format!("no instruction boundary at {address:#x}").into());
    }
    Ok(())
}

fn in_section(address: u64, start: u64, size: u64) -> bool {
    address
        .checked_sub(start)
        .is_some_and(|offset| offset < size)
}

fn read_rel32(bytes: &[u8]) -> i32 {
    i32::from_le_bytes(bytes[..size_of::<i32>()].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_shared_target_and_unsorted_slots() {
        let mut code = NOP5.to_vec();
        code.extend(NOP5);
        code.push(0xc3); // ret
        assert!(validate_instructions(&code, 0, &mut [(5, 10), (0, 10)]).is_ok());
    }

    #[test]
    fn rejects_self_jump() {
        assert!(validate_instructions(&NOP5, 0, &mut [(0, 0)]).is_err());
    }

    #[test]
    fn rejects_duplicate_slots() {
        assert!(validate_instructions(&NOP5, 0, &mut [(0, 0), (0, 0)]).is_err());
    }

    #[test]
    fn rejects_target_inside_instruction() {
        let mut code = NOP5.to_vec();
        code.extend([0x31, 0xc0]); // xor eax, eax
        assert!(validate_instructions(&code, 0, &mut [(0, 6)]).is_err());
    }

    #[test]
    fn rejects_embedded_slot_bytes() {
        // The operand-size prefix and NOP form one six-byte instruction.
        let mut code = vec![0x66];
        code.extend(NOP5);
        code.push(0xc3);
        assert!(validate_instructions(&code, 0, &mut [(1, 6)]).is_err());
    }
}
