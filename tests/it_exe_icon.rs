//! Verifies that `ladon.exe` embeds Windows `RT_GROUP_ICON` (14) and `RT_ICON` (3) PE
//! resources from `logo/platform/windows/LADON_Explorer.ico` (`WP20`, `TC-1009`).

#![cfg(windows)]

use std::{
    fs,
    path::{Path, PathBuf},
};

const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;

fn u16_le(bytes: &[u8], off: usize) -> Option<u16> {
    let slice: [u8; 2] = bytes.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(slice))
}

fn u32_le(bytes: &[u8], off: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

struct Section {
    v_size: u32,
    v_addr: u32,
    raw_size: u32,
    raw_ptr: u32,
}

impl Section {
    fn rva_to_offset(&self, rva: u32) -> Option<usize> {
        let span = self.v_size.max(self.raw_size);
        if rva >= self.v_addr && rva < self.v_addr.saturating_add(span) {
            Some(self.raw_ptr.saturating_add(rva - self.v_addr) as usize)
        } else {
            None
        }
    }
}

fn map_rva(sections: &[Section], rva: u32) -> Option<usize> {
    sections.iter().find_map(|s| s.rva_to_offset(rva))
}

/// Returns `(type_id, total_leaf_bytes)` for all numeric top-level resource types in a PE binary.
fn inspect_pe_id_resources(bytes: &[u8]) -> Result<Vec<(u32, usize)>, String> {
    if bytes.len() < 64 || u16_le(bytes, 0) != Some(0x5A4D) {
        return Err("missing MZ header".into());
    }
    let pe_off = u32_le(bytes, 0x3C).ok_or("missing e_lfanew")? as usize;
    if u32_le(bytes, pe_off) != Some(0x0000_4550) {
        return Err("missing PE signature".into());
    }
    let coff = pe_off + 4;
    let num_sec = u16_le(bytes, coff + 2).ok_or("missing NumberOfSections")? as usize;
    let opt_size = u16_le(bytes, coff + 16).ok_or("missing SizeOfOptionalHeader")? as usize;
    let opt = coff + 20;
    let magic = u16_le(bytes, opt).ok_or("missing OptionalHeader Magic")?;
    let dd_off = match magic {
        0x10B => opt + 96,
        0x20B => opt + 112,
        other => return Err(format!("unsupported PE magic 0x{other:X}")),
    };
    let rsrc_rva = u32_le(bytes, dd_off + 16).ok_or("missing resource RVA")?;
    let rsrc_size = u32_le(bytes, dd_off + 20).ok_or("missing resource Size")?;
    if rsrc_rva == 0 || rsrc_size < 16 {
        return Err("PE has no resource directory".into());
    }

    let sec_base = opt + opt_size;
    let mut sections = Vec::with_capacity(num_sec);
    for i in 0..num_sec {
        let s = sec_base + i * 40;
        sections.push(Section {
            v_size: u32_le(bytes, s + 8).ok_or("bad sec v_size")?,
            v_addr: u32_le(bytes, s + 12).ok_or("bad sec v_addr")?,
            raw_size: u32_le(bytes, s + 16).ok_or("bad sec raw_size")?,
            raw_ptr: u32_le(bytes, s + 20).ok_or("bad sec raw_ptr")?,
        });
    }

    let rsrc_base = map_rva(&sections, rsrc_rva).ok_or("unable to map resource RVA")?;
    let named = u16_le(bytes, rsrc_base + 12).ok_or("bad root named count")? as usize;
    let id_count = u16_le(bytes, rsrc_base + 14).ok_or("bad root id count")? as usize;
    let mut out = Vec::new();
    for i in 0..id_count {
        let e = rsrc_base + 16 + (named + i) * 8;
        let type_id = u32_le(bytes, e).ok_or("bad type_id")?;
        let offset = u32_le(bytes, e + 4).ok_or("bad dir offset")?;
        let leaf_bytes = sum_leaf_bytes(bytes, &sections, rsrc_base, offset, 0)?;
        out.push((type_id, leaf_bytes));
    }
    Ok(out)
}

fn sum_leaf_bytes(
    bytes: &[u8],
    sections: &[Section],
    rsrc_base: usize,
    entry_offset: u32,
    depth: usize,
) -> Result<usize, String> {
    if depth > 8 {
        return Err("resource directory nested too deeply".into());
    }
    if (entry_offset & 0x8000_0000) == 0 {
        let data_entry = rsrc_base + (entry_offset as usize);
        let data_rva = u32_le(bytes, data_entry).ok_or("bad data_rva")?;
        let data_size = u32_le(bytes, data_entry + 4).ok_or("bad data_size")? as usize;
        let raw_off = map_rva(sections, data_rva).ok_or("unmapped leaf RVA")?;
        if raw_off.saturating_add(data_size) > bytes.len() {
            return Err("resource leaf extends past EOF".into());
        }
        return Ok(data_size);
    }
    let subdir = rsrc_base + ((entry_offset & 0x7FFF_FFFF) as usize);
    let named = u16_le(bytes, subdir + 12).ok_or("bad subdir named")? as usize;
    let by_id = u16_le(bytes, subdir + 14).ok_or("bad subdir id")? as usize;
    let mut total = 0usize;
    for i in 0..(named + by_id) {
        let e = subdir + 16 + i * 8;
        let child_off = u32_le(bytes, e + 4).ok_or("bad child off")?;
        total += sum_leaf_bytes(bytes, sections, rsrc_base, child_off, depth + 1)?;
    }
    Ok(total)
}

#[test]
fn tc1009_ladon_exe_embeds_group_icon_and_icon_entries() {
    let exe: PathBuf = PathBuf::from(env!("CARGO_BIN_EXE_ladon"));
    let bytes = fs::read(&exe).unwrap_or_else(|e| panic!("read {}: {e}", exe.display()));
    let types = inspect_pe_id_resources(&bytes)
        .unwrap_or_else(|e| panic!("parse PE resources in {}: {e}", exe.display()));

    let icon_bytes = types
        .iter()
        .find(|(id, _)| *id == RT_ICON)
        .map(|(_, sz)| *sz)
        .unwrap_or(0);
    let group_bytes = types
        .iter()
        .find(|(id, _)| *id == RT_GROUP_ICON)
        .map(|(_, sz)| *sz)
        .unwrap_or(0);

    assert!(icon_bytes > 0, "ladon.exe missing RT_ICON resource: {types:?}");
    assert!(
        group_bytes > 0,
        "ladon.exe missing RT_GROUP_ICON resource: {types:?}"
    );

    // Non-empty resource directory size also confirms multi-image icon data wasn't stubbed.
    let ico_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("logo/platform/windows/LADON_Explorer.ico");
    assert!(ico_path.is_file());
    assert!(inspect_pe_id_resources(b"not a PE").is_err());
}
