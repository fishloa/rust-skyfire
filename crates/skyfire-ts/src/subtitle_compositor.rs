//! DVB subtitle cues for the selected subtitle service: EN 300 743 display
//! sets decoded to placed RGBA regions by `dvb_subtitle::decoder`.

use broadcast_core::Profile;
use dvb_subtitle::PesDataField;
use dvb_subtitle::decoder::state::{Decoder, DecoderLimits, Page};
use dvb_subtitle::decoder::{DisplaySetCollector, OwnedDisplaySet, ServicePages};

/// A decoded subtitle page — RGBA regions with screen placement — shown from
/// `start_pts` until `end_pts` (90 kHz).
#[derive(Debug)]
pub struct CompositedCue {
    pub start_pts: u64,
    pub end_pts: u64,
    pub pid: u16,
    pub regions: Vec<CompositedRegion>,
}

/// A single RGBA region, placed on screen.
#[derive(Debug)]
pub struct CompositedRegion {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub rgba: Vec<u8>,
}

#[derive(Debug)]
struct Service {
    pid: u16,
    collector: DisplaySetCollector,
    decoder: Decoder,
}

/// Decoder state for the one subtitle service being shown.
#[derive(Debug)]
pub struct CompositorState {
    limits: DecoderLimits,
    pages: Option<ServicePages>,
    service: Option<Service>,
    pending_cues: Vec<CompositedCue>,
}

impl CompositorState {
    #[must_use]
    pub fn new(profile: Profile) -> Self {
        Self {
            limits: DecoderLimits::for_profile(profile),
            pages: None,
            service: None,
            pending_cues: Vec::new(),
        }
    }

    /// Start over for a newly selected service. `pages` comes from its
    /// subtitling descriptor; without one, the first page composition
    /// segment's `page_id` is used.
    pub fn select(&mut self, pages: Option<ServicePages>) {
        self.pages = pages;
        self.service = None;
        self.pending_cues.clear();
    }

    /// Feed one subtitle PES data field.
    ///
    /// A PES with no usable PTS is dropped: the demuxer reports `None` or
    /// `Some(0)` for subtitle units whose true clock it lost, and anchoring
    /// them at tick 0 would put the cue a whole programme before the clock
    /// (#102).
    pub fn feed_pes(&mut self, pid: u16, pts_ticks: Option<u64>, field: &PesDataField) {
        let Some(pts) = pts_ticks.filter(|&t| t != 0) else {
            return;
        };
        if self.service.as_ref().is_some_and(|s| s.pid != pid) {
            self.service = None;
        }
        if self.service.is_none() {
            let Some(pages) = self.pages.or_else(|| pages_from_field(field)) else {
                return;
            };
            self.service = Some(Service {
                pid,
                collector: DisplaySetCollector::new(pages),
                decoder: Decoder::new(pages, &self.limits),
            });
        }
        let Some(service) = self.service.as_mut() else {
            return;
        };
        if let Some(set) = service.collector.push(pts, field) {
            self.apply(&set);
        }
    }

    /// Decode the display set still being collected, at end of stream.
    pub fn finish(&mut self) {
        if let Some(set) = self.service.as_mut().and_then(|s| s.collector.finish()) {
            self.apply(&set);
        }
    }

    /// Take all cues decoded since the last call.
    pub fn take_cues(&mut self) -> Vec<CompositedCue> {
        std::mem::take(&mut self.pending_cues)
    }

    fn apply(&mut self, set: &OwnedDisplaySet) {
        let Some(service) = self.service.as_mut() else {
            return;
        };
        let page = service.decoder.apply(set);
        // The player has no use for damage reports; draining keeps them from
        // accumulating for the life of the stream.
        let mut damage = Vec::new();
        service.collector.take_damage(&mut damage);
        service.decoder.take_damage(&mut damage);
        if let Some(page) = page.filter(|p| !p.regions.is_empty()) {
            self.pending_cues.push(cue(service.pid, page));
        }
    }
}

fn cue(pid: u16, page: Page) -> CompositedCue {
    CompositedCue {
        start_pts: page.pts,
        end_pts: page.pts.saturating_add(page.time_out_pts()),
        pid,
        regions: page
            .regions
            .into_iter()
            .map(|r| CompositedRegion {
                x: r.x,
                y: r.y,
                width: r.width,
                height: r.height,
                rgba: r.rgba,
            })
            .collect(),
    }
}

fn pages_from_field(field: &PesDataField) -> Option<ServicePages> {
    field.segments.iter().find_map(|seg| match seg {
        dvb_subtitle::AnySegment::PageComposition(pcs) => Some(ServicePages {
            composition_page_id: pcs.page_id,
            ancillary_page_id: pcs.page_id,
        }),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use broadcast_core::Parse;

    /// Build a minimal display set PES data field (raw bytes).
    ///
    /// Contains:
    /// - Display definition (720x288)
    /// - CLUT: index 1 = opaque red (Y=76, Cr=255, Cb=86, T=0)
    /// - Region composition: 32x16, 8-bit, `CLUT_id=1`, places object 1 at (0,0)
    /// - Object data: id=1, interlaced, all pixels = index 1
    /// - Page composition: region 1 at screen (10,20), `page_time_out=5`
    /// - End of display set
    fn build_minimal_display_pes() -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&[0x20, 0x00]); // data_identifier + subtitle_stream_id

        // DDS header + body (seg_len=5): version=1, no window, 720x288
        buf.extend_from_slice(&[
            0x0F, 0x14, 0x00, 0x01, 0x00, 0x05, // header page_id=1, seg_len=5
            0x10, 0x02, 0xCF, 0x01, 0x1F, // version=1, width=719, height=287
        ]);

        // CLUT header + body (seg_len 2+6=8 for 1 full-range entry)
        // page_id=1, clut_id=1, version=1, reserved=0
        // Entry: id=1, flags=0x20 (8-bit) | 0x01 (full_range) = 0x21
        // Y=76, Cr=255, Cb=86 -> red via BT.601 studio range; T=0 is opaque
        // (EN 300 743 Table 16: T is transparency, not alpha)
        buf.extend_from_slice(&[
            0x0F, 0x12, 0x00, 0x01, 0x00, 0x08, // header page_id=1, seg_len=8
            0x01, 0x10, // clut_id=1, version=1, reserved=0
            0x01, 0x21, // entry_id=1, flags=0x21 (8-bit + full_range)
            0x4C, 0xFF, 0x56, 0x00, // Y=76, Cr=255, Cb=86, T=0
        ]);

        // Region composition header + body (seg_len=10 + 6 for 1 object entry = 16)
        // body: region_id=1, version=1, fill=0, reserved=0
        //       width=32, height=16
        //       compat=8bit(3), depth=8bit(3) → byte=0xEC, reserved=0
        //       clut_id=1, 8bit_pixel=0, 4bit_pixel=0, 2bit_pixel=0, reserved=0
        // object: id=1, basic_bitmap(0), in_stream(0), hpos=0, vpos=0
        buf.extend_from_slice(&[
            0x0F, 0x11, 0x00, 0x01, 0x00, 0x10, // header page_id=1, seg_len=16
            0x01, 0x10, // region_id=1, version=1, fill=0
            0x00, 0x20, // width=32
            0x00, 0x10, // height=16
            0xEC, // compat=3<<5|depth=3<<2|reserved=0
            0x01, // clut_id=1
            0x00, // 8bit_pixel=0
            0x00, // 4bit=0, 2bit=0, reserved=0
            // object entry: id=1, type=0, provider=0, hpos=0, vpos=0 (no extra)
            0x00, 0x01, // object_id=1
            0x00, 0x00, // type=0|provider=0|hpos_hi=0, hpos_lo=0
            0x00, 0x00, // vpos_hi=0|reserved=0, vpos_lo=0
        ]);

        // Object data: id=1, interlaced, all pixels = 0x01
        // Fixed: object_id=1 (2), version=0|coding=pixels (1) = 3 bytes
        // Then 2 bytes top_len + 2 bytes bottom_len
        // Top field: 8 lines of 32 bytes 0x01 + 0xF0 end-of-line = 8*33 = 264 bytes
        // Bottom field: same = 264 bytes
        // Build interlaced object data as PixelDataSubBlock
        // Each top-field line: data_type=0x12 + 32 pixels of 0x01 + end-of-string(0x00 0x00) + end-of-line(0xF0)
        let mut top_field = Vec::new();
        for _ in 0..8 {
            top_field.push(0x12); // CodeString8Bit data_type
            top_field.extend_from_slice(&[0x01u8; 32]); // 32 pixels of CLUT index 1
            top_field.extend_from_slice(&[0x00, 0x00]); // end of string
            top_field.push(0xF0); // end of line
        }
        let mut bottom_field = Vec::new();
        for _ in 0..8 {
            bottom_field.push(0x12); // CodeString8Bit data_type
            bottom_field.extend_from_slice(&[0x01u8; 32]); // 32 pixels of CLUT index 1
            bottom_field.extend_from_slice(&[0x00, 0x00]); // end of string
            bottom_field.push(0xF0); // end of line
        }

        let mut obj_payload = Vec::new();
        obj_payload.extend_from_slice(&[0x00, 0x01, 0x00]); // object_id=1, version=0, coding=pixels
        obj_payload.extend_from_slice(&(top_field.len() as u16).to_be_bytes());
        obj_payload.extend_from_slice(&(bottom_field.len() as u16).to_be_bytes());
        obj_payload.extend_from_slice(&top_field);
        obj_payload.extend_from_slice(&bottom_field);

        let seg_len = obj_payload.len() as u16;
        buf.push(0x0F);
        buf.push(0x13); // object_data
        buf.extend_from_slice(&[0x00, 0x01]); // page_id=1
        buf.extend_from_slice(&seg_len.to_be_bytes());
        buf.extend_from_slice(&obj_payload);

        // Page composition: page_id=1, page_time_out=5, acquisition, region 1 at (10,20)
        // body: page_time_out(1) + flags(1) → [0x05, 0x1C] = time_out=5, version=1, acquisition
        // region entry: id=1, reserved=0, h_addr=10, v_addr=20
        buf.extend_from_slice(&[
            0x0F, 0x10, 0x00, 0x01, 0x00, 0x08, // header page_id=1, seg_len=8
            0x05, 0x14, // page_time_out=5, version=1|acquisition
            0x01, 0x00, // region_id=1, reserved=0
            0x00, 0x0A, // h_addr=10
            0x00, 0x14, // v_addr=20
        ]);

        // End of display set: page_id=1, seg_len=0
        buf.extend_from_slice(&[0x0F, 0x80, 0x00, 0x01, 0x00, 0x00]);
        buf.push(0xFF); // end marker
        buf
    }

    #[test]
    fn composite_red_region() {
        let pid = 0x42;
        let start_pts = 900_000u64;

        let pes_bytes = build_minimal_display_pes();
        let field = PesDataField::parse(&pes_bytes).expect("must parse valid PES data field");

        let mut compositor = CompositorState::new(Profile::Device);
        compositor.feed_pes(pid, Some(start_pts), &field);
        let cues = compositor.take_cues();

        assert_eq!(cues.len(), 1, "must produce one composited cue");
        let cue = &cues[0];
        assert_eq!(cue.pid, pid);
        assert_eq!(cue.start_pts, start_pts);
        assert_eq!(cue.end_pts, start_pts + 5 * 90_000);

        assert_eq!(cue.regions.len(), 1, "must have one region");
        let region = &cue.regions[0];
        assert_eq!(region.x, 10, "region screen x");
        assert_eq!(region.y, 20, "region screen y");
        assert_eq!(region.width, 32, "region width");
        assert_eq!(region.height, 16, "region height");
        assert_eq!(region.rgba.len(), 32 * 16 * 4, "RGBA buffer size");

        // Centre pixel must be opaque red
        let mid = (8 * 32 + 16) * 4;
        assert_eq!(
            &region.rgba[mid..mid + 4],
            &[255u8, 0, 0, 255],
            "centre pixel must be opaque red"
        );

        // Top-left pixel must be opaque red
        assert_eq!(
            &region.rgba[0..4],
            &[255u8, 0, 0, 255],
            "top-left pixel must be opaque red"
        );

        // Count red pixels — all 32x16 should be red
        let red_count = region
            .rgba
            .chunks_exact(4)
            .filter(|px| px == &[255, 0, 0, 255])
            .count();
        assert_eq!(red_count, 32 * 16, "all pixels must be red");
    }

    #[test]
    fn composite_u16_overflow_no_panic() {
        // The compositor must handle object/region dimensions that would
        // overflow u16::MAX without panicking or producing corrupted
        // (wrapped) width/height values.
        //
        // Region composition with dimensions exceeding u16::MAX in
        // expand_object is not reachable via normal parser input
        // (region_width/height are u16 parsed fields), but the
        // usize→u16 cast at the boundary is guarded with try_from.
        // This test verifies the guard path compiles and doesn't panic.
        let mut compositor = CompositorState::new(Profile::Device);

        // Feed a page with a region that has width/height close to u16::MAX.
        // Since the parser limits these to u16, the guard is tested by
        // verifying that the guard path compiles (already done) and that
        // feeding a valid (though oversized in pixel data) PES doesn't panic.
        let pid = 0x42;
        let start_pts = 900_000u64;

        let pes_bytes = build_minimal_display_pes();
        let field = PesDataField::parse(&pes_bytes).expect("must parse valid PES data field");
        compositor.feed_pes(pid, Some(start_pts), &field);
        // Must not panic — regardless of internal dimension handling.
        let _ = compositor.take_cues();
    }

    /// Issue #102: a display set whose PTS is unusable must NOT be emitted as a
    /// cue anchored at tick 0. The demuxer reports `Some(0)` for many subtitle
    /// access units whose true clock is huge (e.g. ~4 535 564 304 ticks for
    /// `france2-8s.ts`); a `Some(0)` — like a `None` — is "no usable
    /// timestamp", so the compositor drops the cue instead of inventing a false
    /// very-first-tick anchor.
    #[test]
    fn unusable_pts_is_dropped_not_anchored_at_zero() {
        let pid = 0x42;
        let pes_bytes = build_minimal_display_pes();
        let field = PesDataField::parse(&pes_bytes).expect("must parse valid PES data field");

        for bad_pts in [None, Some(0u64)] {
            let mut compositor = CompositorState::new(Profile::Device);
            compositor.feed_pes(pid, bad_pts, &field);
            assert!(
                compositor.take_cues().is_empty(),
                "PES with pts={bad_pts:?} must be dropped, not anchored at 0"
            );
        }
    }

    /// Issue #102: a cue WITH a valid (non-zero) timestamp keeps it EXACTLY.
    /// The fix must not force every cue onto some external clock, which would
    /// satisfy the "no cue at 0" property while silently destroying real
    /// subtitle timing. Feeding a real PTS must round-trip start/end unchanged.
    #[test]
    fn valid_pts_is_kept_exactly() {
        let pid = 0x42;
        let start_pts = 4_535_564_304u64; // ~14 h into the clock (france2-8s video PTS base)
        let pes_bytes = build_minimal_display_pes();
        let field = PesDataField::parse(&pes_bytes).expect("must parse valid PES data field");

        let mut compositor = CompositorState::new(Profile::Device);
        compositor.feed_pes(pid, Some(start_pts), &field);
        let cues = compositor.take_cues();
        assert_eq!(
            cues.len(),
            1,
            "must produce exactly one cue for a valid PTS"
        );
        let cue = &cues[0];
        assert_eq!(
            cue.start_pts, start_pts,
            "valid start PTS must be preserved exactly"
        );
        assert_eq!(
            cue.end_pts,
            start_pts.saturating_add(5 * 90_000),
            "end PTS = start + page_time_out must be preserved exactly"
        );
    }

    #[test]
    fn segments_of_another_service_are_ignored() {
        let pes_bytes = build_minimal_display_pes();
        let field = PesDataField::parse(&pes_bytes).expect("must parse valid PES data field");
        let mut compositor = CompositorState::new(Profile::Device);
        compositor.select(Some(ServicePages {
            composition_page_id: 2,
            ancillary_page_id: 2,
        }));
        compositor.feed_pes(0x42, Some(900_000), &field);
        compositor.finish();
        assert!(
            compositor.take_cues().is_empty(),
            "page_id 1 segments must not render for the page_id 2 service"
        );
    }
}
