//! What a video BIOS service changed in the VGA's registers, written out
//! again through the I/O ports. The BIOS's services here set the registers
//! directly, but a virtual-8086 monitor such as Windows' VDD keeps its own
//! copy of them from the port writes it traps, as a real BIOS makes them.
//! After a service in V86 mode the BIOS writes the changes to the ports
//! once more (`bios::PORT_ACCESSES`), for the monitor to see; to the VGA
//! they are the values it already holds.

use super::vga::VgaCard;
use crate::bios::PortAccess;

/// The VGA's registers, as a program reaches them through the ports.
#[derive(Clone)]
pub struct Registers {
    misc: u8,
    sequencer: [u8; 5],
    sequencer_index: u8,
    graphics: [u8; 9],
    graphics_index: u8,
    crtc: [u8; 25],
    crtc_index: u8,
    attributes: [u8; 21],
    attribute_flip_flop: bool,
    dac_mask: u8,
    palette: Vec<u8>,
    dac_write_index: u8,
    dac_read_index: u8,
    dac_reading: bool,
    s3: Option<S3Registers>,
}

/// An S3's own registers, which its BIOS sets through the ports too: the
/// CRTC's from 31h up as reads of 3D5h give them, the sequencer's from
/// 09h up as they are held.
#[derive(Clone, PartialEq)]
struct S3Registers {
    crtc: [u8; 0x80],
    seq: [u8; 0x20],
}

/// The S3's CRTC registers a BIOS service may change, without the ones
/// that unlock the others (38h, 39h), the read-only IDs and straps, and
/// the cursor's colour stacks, whose writes move them on.
fn s3_crtc_written(index: usize) -> bool {
    !matches!(index, 0x2D..=0x30 | 0x36..=0x39 | 0x42 | 0x4A | 0x4B) && (0x31..0x80).contains(&index)
}

/// The S3's sequencer registers a BIOS service may change, without the
/// one that unlocks the others (08h) and SR17's signature.
fn s3_seq_written(index: usize) -> bool {
    (0x09..0x20).contains(&index) && index != 0x17
}

impl Registers {
    /// The VGA's registers and, on an S3, the chip's own.
    pub fn of_bus(bus: &crate::bus::Bus) -> Self {
        let vga = &bus.vga;
        let mut r = Self::of(vga);
        if vga.adapter.is_s3() {
            let mut crtc = [0; 0x80];
            for (i, value) in crtc.iter_mut().enumerate().skip(0x19) {
                *value = vga.s3.peek_crtc(i as u8, vga, bus.vbe.bank, bus.vbe.start_high);
            }
            crtc[0x38] = vga.s3.crtc(0x38);
            crtc[0x39] = vga.s3.crtc(0x39);
            let mut seq = [0; 0x20];
            for (i, value) in seq.iter_mut().enumerate().skip(0x08) {
                *value = vga.s3.seq(i as u8);
            }
            r.s3 = Some(S3Registers { crtc, seq });
        }
        r
    }

    pub fn of(vga: &VgaCard) -> Self {
        Registers {
            misc: vga.misc_output_reg,
            sequencer: vga.sequencer_regs,
            sequencer_index: vga.sequencer_index,
            graphics: vga.graphics_regs,
            graphics_index: vga.graphics_index,
            crtc: vga.crtc_regs,
            crtc_index: vga.crtc_index,
            attributes: vga.attribute_regs,
            attribute_flip_flop: vga.attribute_flip_flop,
            dac_mask: vga.dac_mask,
            palette: vga.palette.clone(),
            dac_write_index: vga.dac_write_index,
            dac_read_index: vga.dac_read_index,
            dac_reading: vga.dac_state == 3,
            s3: None,
        }
    }
}

impl Registers {
    /// Have every VGA register written as `after` holds it, whatever it
    /// held: a DOS box's registers Windows keeps aren't the card's. An S3's
    /// own registers stay as they were, for those the service changed.
    pub fn forget_vga(&mut self, after: &Registers) {
        let mut r = after.clone();
        r.misc = !r.misc;
        r.sequencer.iter_mut().chain(&mut r.graphics).chain(&mut r.crtc).chain(&mut r.attributes).for_each(|v| *v = !*v);
        r.dac_mask = !r.dac_mask;
        r.palette.iter_mut().for_each(|v| *v = !*v & 0x3F);
        r.s3 = self.s3.take();
        *self = r;
    }

    /// Have the attribute controller's palette and the DAC's written
    /// whatever they held, which a machine's BIOS data area doesn't tell.
    pub fn forget_palette(&mut self, after: &Registers) {
        for (old, new) in self.attributes.iter_mut().zip(&after.attributes) {
            *old = !*new;
        }
        for (old, new) in self.palette.iter_mut().zip(&after.palette) {
            *old = !*new & 0x3F;
        }
    }

    /// Put the registers back as they were.
    fn restore(&self, vga: &mut VgaCard) {
        vga.forget_layout();
        vga.misc_output_reg = self.misc;
        vga.sequencer_regs = self.sequencer;
        vga.sequencer_index = self.sequencer_index;
        vga.graphics_regs = self.graphics;
        vga.graphics_index = self.graphics_index;
        vga.crtc_regs = self.crtc;
        vga.crtc_index = self.crtc_index;
        vga.attribute_regs = self.attributes;
        vga.attribute_flip_flop = self.attribute_flip_flop;
        vga.dac_mask = self.dac_mask;
        vga.palette.clone_from(&self.palette);
        vga.dac_write_index = self.dac_write_index;
        vga.dac_read_index = self.dac_read_index;
    }
}

/// All of the display but its memory: the VGA's registers, the S3's, a
/// Voodoo3's or Banshee's mode registers, the VESA mode and what the
/// screen shows. A video BIOS service for a DOS box whose video ports
/// Windows traps (one in a window) leaves the card as it was: Windows
/// keeps that machine's display itself, from the port writes the service
/// makes (`writes`).
pub struct Display {
    registers: Registers,
    attribute_index: u8,
    dac_state: u8,
    dac_step: u8,
    dac_8bit: bool,
    latched_start_addr: usize,
    latched_pan: u8,
    fixed_timing: Option<super::crt::CrtTiming>,
    s3: super::s3::S3,
    banshee: Option<crate::voodoo::banshee::ModeRegs>,
    vbe: (Option<super::vbe::VbeMode>, Option<u32>, bool, u32, u32, u32, u32, u8),
    video_mode: super::VideoMode,
}

impl Display {
    pub fn of(bus: &crate::bus::Bus) -> Self {
        let (vga, vbe) = (&bus.vga, &bus.vbe);
        Display {
            registers: Registers::of(vga),
            attribute_index: vga.attribute_index,
            dac_state: vga.dac_state,
            dac_step: vga.dac_step,
            dac_8bit: vga.dac_8bit,
            latched_start_addr: vga.latched_start_addr,
            latched_pan: vga.latched_pan,
            fixed_timing: vga.fixed_timing(),
            s3: vga.s3.clone(),
            banshee: bus.banshee().map(|b| b.mode_regs()),
            vbe: (
                vbe.mode,
                *vbe.lfb_base,
                vbe.lfb,
                vbe.bank,
                vbe.pitch,
                vbe.start,
                vbe.latched_start,
                vbe.start_high,
            ),
            video_mode: bus.video_mode,
        }
    }

    pub fn restore(self, bus: &mut crate::bus::Bus) {
        let vga = &mut bus.vga;
        self.registers.restore(vga);
        vga.attribute_index = self.attribute_index;
        vga.dac_state = self.dac_state;
        vga.dac_step = self.dac_step;
        vga.dac_8bit = self.dac_8bit;
        vga.latched_start_addr = self.latched_start_addr;
        vga.latched_pan = self.latched_pan;
        vga.set_fixed_timing(self.fixed_timing);
        vga.s3 = self.s3;
        vga.mark_dirty_full();
        let vbe = &mut bus.vbe;
        (
            vbe.mode,
            *vbe.lfb_base,
            vbe.lfb,
            vbe.bank,
            vbe.pitch,
            vbe.start,
            vbe.latched_start,
            vbe.start_high,
        ) = self.vbe;
        bus.video_mode = self.video_mode;
        // A Voodoo3's or Banshee's desktop stays on, with the timing its
        // registers and the VGA's make.
        if let Some(regs) = &self.banshee {
            bus.banshee_restore_mode_regs(regs);
        }
    }
}

/// The port accesses that set the registers that differ between `before`
/// and `after` to their values in `after`, in the order a BIOS's mode set
/// makes them, leaving the index registers, the attribute flip-flop and
/// the DAC's index as `after` has them.
pub fn writes(before: &Registers, after: &Registers) -> Vec<PortAccess> {
    use PortAccess::{In, Out};
    let mut out = Vec::new();
    let color = after.misc & 1 != 0;
    let (crtc_port, status_port) = if color { (0x3D4, 0x3DA) } else { (0x3B4, 0x3BA) };
    if before.misc != after.misc {
        out.push(Out(0x3C2, after.misc));
    }
    indexed(&mut out, 0x3C4, &before.sequencer, &after.sequencer, after.sequencer_index);
    // The timing registers 00h-07h take writes only with the protection
    // bit of 11h clear.
    let crtc_changed = |i: usize| before.crtc[i] != after.crtc[i];
    if (0..=7).any(crtc_changed) && after.crtc[0x11] & 0x80 != 0 {
        out.push(Out(crtc_port, 0x11));
        out.push(Out(crtc_port + 1, after.crtc[0x11] & 0x7F));
        let mut unprotected = before.crtc;
        unprotected[0x11] = !after.crtc[0x11];
        indexed(&mut out, crtc_port, &unprotected, &after.crtc, after.crtc_index);
    } else {
        indexed(&mut out, crtc_port, &before.crtc, &after.crtc, after.crtc_index);
    }
    if let (Some(old), Some(new)) = (&before.s3, &after.s3) {
        s3_writes(&mut out, crtc_port, old, new, after);
    }
    indexed(&mut out, 0x3CE, &before.graphics, &after.graphics, after.graphics_index);
    if before.attributes != after.attributes {
        out.push(In(status_port));
        for (i, (&old, &new)) in before.attributes.iter().zip(&after.attributes).enumerate() {
            if old != new {
                out.push(Out(0x3C0, i as u8));
                out.push(Out(0x3C0, new));
            }
        }
        // Palette access off again: the screen shows.
        out.push(Out(0x3C0, 0x20));
        if !after.attribute_flip_flop {
            out.push(In(status_port));
        }
    }
    if before.dac_mask != after.dac_mask {
        out.push(Out(0x3C6, after.dac_mask));
    }
    let changed: Vec<usize> = (0..256).filter(|&i| before.palette[3 * i..3 * i + 3] != after.palette[3 * i..3 * i + 3]).collect();
    if !changed.is_empty() {
        let mut next = None;
        for &i in &changed {
            if next != Some(i) {
                out.push(Out(0x3C8, i as u8));
            }
            for &component in &after.palette[3 * i..3 * i + 3] {
                out.push(Out(0x3C9, component));
            }
            next = Some(i + 1);
        }
        out.push(if after.dac_reading { Out(0x3C7, after.dac_read_index) } else { Out(0x3C8, after.dac_write_index) });
    }
    out
}

/// The S3's own registers that changed, as its BIOS writes them: unlocked
/// first (CR38 48h and CR39 A5h for the CRTC's, SR08 06h for the
/// sequencer's), locked again as `after` has them, then the index it
/// leaves. A mode set's enhanced mapping and pixel format reach the card
/// this way under Windows' VDD, which only passes on the writes it traps.
fn s3_writes(out: &mut Vec<PortAccess>, crtc_port: u16, before: &S3Registers, after: &S3Registers, vga: &Registers) {
    use PortAccess::Out;
    let crtc: Vec<usize> = (0..0x80).filter(|&i| s3_crtc_written(i) && before.crtc[i] != after.crtc[i]).collect();
    let locks_changed = before.crtc[0x38..=0x39] != after.crtc[0x38..=0x39];
    if !crtc.is_empty() || locks_changed {
        out.extend([Out(crtc_port, 0x38), Out(crtc_port + 1, 0x48), Out(crtc_port, 0x39), Out(crtc_port + 1, 0xA5)]);
        for i in crtc {
            out.extend([Out(crtc_port, i as u8), Out(crtc_port + 1, after.crtc[i])]);
        }
        out.extend([Out(crtc_port, 0x38), Out(crtc_port + 1, after.crtc[0x38])]);
        out.extend([Out(crtc_port, 0x39), Out(crtc_port + 1, after.crtc[0x39])]);
        out.push(Out(crtc_port, vga.crtc_index));
    }
    let seq: Vec<usize> = (0..0x20).filter(|&i| s3_seq_written(i) && before.seq[i] != after.seq[i]).collect();
    if !seq.is_empty() || before.seq[0x08] != after.seq[0x08] {
        out.extend([Out(0x3C4, 0x08), Out(0x3C5, 0x06)]);
        for i in seq {
            out.extend([Out(0x3C4, i as u8), Out(0x3C5, after.seq[i])]);
        }
        out.extend([Out(0x3C4, 0x08), Out(0x3C5, after.seq[0x08]), Out(0x3C4, vga.sequencer_index)]);
    }
}

/// The changed registers of an index/data pair at `port` and `port + 1`,
/// then the index `after` leaves.
fn indexed(out: &mut Vec<PortAccess>, port: u16, before: &[u8], after: &[u8], index: u8) {
    let mut any = false;
    for (i, (&old, &new)) in before.iter().zip(after).enumerate() {
        if old != new {
            out.push(PortAccess::Out(port, i as u8));
            out.push(PortAccess::Out(port + 1, new));
            any = true;
        }
    }
    if any {
        out.push(PortAccess::Out(port, index));
    }
}

#[cfg(test)]
mod tests {
    use super::PortAccess::{In, Out};
    use super::*;

    fn registers() -> Registers {
        let mut vga = VgaCard::new();
        vga.misc_output_reg = 0x67;
        Registers::of(&vga)
    }

    #[test]
    fn nothing_changed_nothing_written() {
        assert!(writes(&registers(), &registers()).is_empty());
    }

    #[test]
    fn changed_registers_then_the_index_left() {
        let before = registers();
        let mut after = before.clone();
        after.sequencer[2] = 0x0F;
        after.sequencer_index = 0x04;
        after.crtc[0x0E] = 0x12;
        after.crtc_index = 0x0F;
        assert_eq!(
            writes(&before, &after),
            [Out(0x3C4, 2), Out(0x3C5, 0x0F), Out(0x3C4, 4), Out(0x3D4, 0x0E), Out(0x3D5, 0x12), Out(0x3D4, 0x0F)]
        );
    }

    #[test]
    fn protected_timing_registers_are_unlocked_first() {
        let mut before = registers();
        before.crtc[0x11] = 0x8E;
        let mut after = before.clone();
        after.crtc[0x01] = !before.crtc[0x01];
        assert_eq!(
            writes(&before, &after),
            [Out(0x3D4, 0x11), Out(0x3D5, 0x0E), Out(0x3D4, 0x01), Out(0x3D5, after.crtc[0x01]), Out(0x3D4, 0x11), Out(0x3D5, 0x8E), Out(0x3D4, 0)]
        );
    }

    #[test]
    fn attributes_between_flip_flop_resets_and_the_dac_in_runs() {
        let before = registers();
        let mut after = before.clone();
        after.attributes[3] = 0x3B;
        after.palette[3 * 5..3 * 7].copy_from_slice(&[1, 2, 3, 4, 5, 6]);
        after.palette[3 * 9..3 * 10].copy_from_slice(&[7, 8, 9]);
        after.dac_write_index = 0x10;
        assert_eq!(
            writes(&before, &after),
            [
                In(0x3DA), Out(0x3C0, 3), Out(0x3C0, 0x3B), Out(0x3C0, 0x20), In(0x3DA),
                Out(0x3C8, 5), Out(0x3C9, 1), Out(0x3C9, 2), Out(0x3C9, 3), Out(0x3C9, 4), Out(0x3C9, 5), Out(0x3C9, 6),
                Out(0x3C8, 9), Out(0x3C9, 7), Out(0x3C9, 8), Out(0x3C9, 9),
                Out(0x3C8, 0x10),
            ]
        );
    }

    /// An S3 left in Windows' 640x480 at 256 colours: enhanced mapping
    /// (CR31 bit 3), enhanced 256-colour mode (CR3A bit 4), the frame
    /// buffer on (CR58 bit 4), the registers locked.
    fn s3_registers() -> Registers {
        let mut r = registers();
        let mut crtc = [0; 0x80];
        crtc[0x31] = 0x08;
        crtc[0x3A] = 0x15;
        crtc[0x58] = 0x13;
        crtc[0x39] = 0xA0;
        r.s3 = Some(S3Registers { crtc, seq: [0; 0x20] });
        r
    }

    #[test]
    fn s3_registers_a_mode_set_changed_are_unlocked_written_and_locked() {
        // Without them, Windows' VDD passes on a DOS mode set's VGA
        // registers only, and the card stays in its enhanced mode.
        let before = s3_registers();
        let mut after = before.clone();
        let s3 = after.s3.as_mut().unwrap();
        s3.crtc[0x31] = 0x05;
        s3.crtc[0x3A] = 0x05;
        s3.crtc[0x58] = 0x03;
        s3.crtc[0x38] = 0x48;
        s3.crtc[0x39] = 0xA5;
        s3.seq[0x08] = 0x06;
        s3.seq[0x15] = 0x03;
        after.crtc_index = 0x0E;
        after.sequencer_index = 0x01;
        assert_eq!(
            writes(&before, &after),
            [
                Out(0x3D4, 0x38), Out(0x3D5, 0x48), Out(0x3D4, 0x39), Out(0x3D5, 0xA5),
                Out(0x3D4, 0x31), Out(0x3D5, 0x05), Out(0x3D4, 0x3A), Out(0x3D5, 0x05), Out(0x3D4, 0x58), Out(0x3D5, 0x03),
                Out(0x3D4, 0x38), Out(0x3D5, 0x48), Out(0x3D4, 0x39), Out(0x3D5, 0xA5), Out(0x3D4, 0x0E),
                Out(0x3C4, 0x08), Out(0x3C5, 0x06), Out(0x3C4, 0x15), Out(0x3C5, 0x03),
                Out(0x3C4, 0x08), Out(0x3C5, 0x06), Out(0x3C4, 0x01),
            ]
        );
    }

    #[test]
    fn s3_registers_that_did_not_change_are_not_written() {
        assert!(writes(&s3_registers(), &s3_registers()).is_empty());
    }

    #[test]
    fn a_dos_box_mode_set_writes_all_vga_registers_and_the_changed_s3_ones() {
        let mut before = s3_registers();
        let mut after = before.clone();
        after.s3.as_mut().unwrap().crtc[0x31] = 0x05;
        before.forget_vga(&after);
        let out = writes(&before, &after);
        assert!(out.windows(2).any(|w| w == [Out(0x3D4, 0x31), Out(0x3D5, 0x05)]));
        assert!(!out.windows(2).any(|w| w[0] == Out(0x3D4, 0x3A)));
        assert!(out.windows(2).any(|w| w == [Out(0x3D4, 0x13), Out(0x3D5, after.crtc[0x13])]));
    }
}
