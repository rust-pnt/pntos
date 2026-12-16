//! Finding the pntos probes in an ELF file, from its `.note.stapsdt` section.

use anyhow::{Context, Result};
use object::{Object, ObjectSection, ObjectSegment, SegmentFlags};
use pntos_otel_common::PROBES;

/// A probe to attach to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Probe {
    /// The file offset of the probe's `nop`.
    pub offset: u64,
    /// The probe's index in [`PROBES`], which becomes the attach cookie.
    pub cookie: u64,
}

/// The pntos probes in `data`, an ELF file. Probes in code the linker removed
/// are skipped, since their addresses aren't in an executable segment.
pub fn probes(data: &[u8]) -> Result<Vec<Probe>> {
    let file = object::File::parse(data).context("parsing the ELF file")?;
    let Some(notes) = file.section_by_name(".note.stapsdt") else {
        return Ok(Vec::new());
    };
    let notes = notes.data().context("reading .note.stapsdt")?;
    let base_section = file.section_by_name(".stapsdt.base").map(|s| s.address());
    let executable: Vec<(u64, u64, u64)> = file
        .segments()
        .filter(|s| matches!(s.flags(), SegmentFlags::Elf { p_flags } if p_flags & object::elf::PF_X != 0))
        .map(|s| (s.address(), s.size(), s.file_range().0))
        .collect();

    let mut out = Vec::new();
    for note in Notes(notes) {
        if note.provider != "pntos" {
            continue;
        }
        let Some(cookie) = PROBES.iter().position(|p| *p == note.name) else {
            continue;
        };
        let address = match base_section {
            Some(section) if note.base != 0 => {
                note.pc.wrapping_add(section).wrapping_sub(note.base)
            }
            _ => note.pc,
        };
        let segment = executable
            .iter()
            .find(|(start, size, _)| (*start..start + size).contains(&address));
        if let Some((start, _, file_offset)) = segment {
            out.push(Probe {
                offset: address - start + file_offset,
                cookie: cookie as u64,
            });
        }
    }
    Ok(out)
}

/// One SDT note.
struct Note<'a> {
    pc: u64,
    base: u64,
    provider: &'a str,
    name: &'a str,
}

/// The notes in a `.note.stapsdt` section.
struct Notes<'a>(&'a [u8]);

impl<'a> Iterator for Notes<'a> {
    type Item = Note<'a>;

    fn next(&mut self) -> Option<Note<'a>> {
        loop {
            let word = |i: usize| -> Option<usize> {
                Some(u32::from_ne_bytes(self.0.get(i..i + 4)?.try_into().ok()?) as usize)
            };
            let (name_size, desc_size, kind) = (word(0)?, word(4)?, word(8)?);
            let name_end = 12 + name_size.next_multiple_of(4);
            let desc = self.0.get(name_end..name_end + desc_size)?;
            let owner = self.0.get(12..12 + name_size)?;
            self.0 = self
                .0
                .get(name_end + desc_size.next_multiple_of(4)..)
                .unwrap_or(&[]);
            // Type 3 with owner "stapsdt" is a SystemTap probe.
            if kind != 3 || owner != b"stapsdt\0" {
                continue;
            }
            let u64_at = |i: usize| Some(u64::from_ne_bytes(desc.get(i..i + 8)?.try_into().ok()?));
            let mut strings = desc.get(24..)?.split(|b| *b == 0);
            let mut text = || std::str::from_utf8(strings.next()?).ok();
            return Some(Note {
                pc: u64_at(0)?,
                base: u64_at(8)?,
                provider: text()?,
                name: text()?,
            });
        }
    }
}
