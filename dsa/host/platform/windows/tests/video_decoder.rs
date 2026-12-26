//! The copy of a decoded picture out of the decoder's padded surface.

use dsa_host_core::video::{Codec, MAX_PENDING};
use dsa_host_windows::video_decoder::{
    free_unused_libraries, parse_probe, picture_from_planes, probe_line, PacketTimes, UNLOAD_CALLS,
};

#[test]
fn nfr1_the_video_probe_report_round_trips_the_formats_the_gpu_decodes() {
    let text = [
        probe_line(Codec::H264, &Ok(())),
        probe_line(Codec::Hevc, &Err("no decoder\nhere".into())),
        probe_line(Codec::Av1, &Ok(())),
        "garbage".to_string(),
    ]
    .join("\n");
    assert_eq!(parse_probe(&text), vec![Codec::H264, Codec::Av1]);
    assert_eq!(probe_line(Codec::Hevc, &Err("a\nb".into())), "no HEVC: a b");
}

/// A 4x2 visible picture in a surface of pitch 8 and 4 rows: luma rows are 10, 11 (then
/// padding rows), chroma row 20 starts after 4 rows.
fn surface() -> Vec<u8> {
    let pitch = 8;
    let mut data = vec![0xee; pitch * (4 + 2)];
    data[..4].copy_from_slice(&[10, 10, 10, 10]);
    data[8..12].copy_from_slice(&[11, 11, 11, 11]);
    data[32..36].copy_from_slice(&[20, 21, 20, 21]);
    data
}

#[test]
fn pr4_a_picture_is_its_visible_rows_of_both_planes() {
    let picture = picture_from_planes(5, &surface(), 8, 4, 4, 2).expect("a picture");
    assert_eq!(picture.id, 5);
    assert_eq!((picture.width, picture.height, picture.stride), (4, 2, 4));
    assert_eq!(
        picture.nv12,
        vec![10, 10, 10, 10, 11, 11, 11, 11, 20, 21, 20, 21]
    );
}

#[test]
fn pr4_an_odd_width_keeps_whole_chroma_pairs() {
    let picture = picture_from_planes(1, &surface(), 8, 4, 3, 2).expect("a picture");
    assert_eq!(picture.stride, 4);
    assert_eq!(picture.nv12.len(), 4 * 3);
}

#[test]
fn pr4_a_surface_too_short_for_its_size_gives_no_picture() {
    assert!(picture_from_planes(1, &[0; 10], 8, 4, 4, 2).is_none());
    assert!(picture_from_planes(1, &surface(), 2, 4, 4, 2).is_none());
    assert!(picture_from_planes(1, &surface(), 8, 1, 4, 2).is_none());
}

#[cfg(windows)]
#[test]
fn nfr2_the_decoders_let_their_device_go_with_the_last_of_them() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use dsa_host_core::video::VideoDecoders;
    use dsa_host_windows::video_decoder::MediaFoundationDecoders;

    let let_go = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&let_go);
    let device_released = Arc::new(AtomicUsize::new(0));
    let released_log = Arc::clone(&device_released);
    let decoders = MediaFoundationDecoders::lazy(
        Box::new(move |line: &str| {
            if line.contains(
                "the last decoder closed; its GPU device and Media Foundation were let go",
            ) {
                released_log.fetch_add(1, Ordering::SeqCst);
            }
        }),
        Box::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
        }),
    );
    let first = match decoders.open(Codec::H264, 1280, 720) {
        Ok(decoder) => decoder,
        Err(why) => {
            eprintln!("skipped: this machine decodes no H.264 on a GPU ({why})");
            return;
        }
    };
    let second = decoders
        .open(Codec::H264, 1280, 720)
        .expect("a second decoder shares the first one's device");
    drop(first);
    // Dropping a decoder notifies the trim hook once, while the shared device stays open
    // because the second decoder still holds it.
    let after_first = let_go.load(Ordering::SeqCst);
    assert_eq!(after_first, 1);
    decoders.all_closed();
    assert_eq!(let_go.load(Ordering::SeqCst), after_first);
    assert_eq!(device_released.load(Ordering::SeqCst), 0);
    drop(second);
    let after_second = let_go.load(Ordering::SeqCst);
    assert_eq!(after_second, 2);
    decoders.all_closed();
    assert_eq!(let_go.load(Ordering::SeqCst), after_second + 1);
    assert_eq!(device_released.load(Ordering::SeqCst), 1);
    // Nothing opened since: nothing more to let go.
    decoders.all_closed();
    assert_eq!(let_go.load(Ordering::SeqCst), after_second + 1);
    assert_eq!(device_released.load(Ordering::SeqCst), 1);
    // A decoder opened after that makes a new device, and lets it go in turn.
    let again = decoders
        .open(Codec::H264, 1280, 720)
        .expect("a decoder opens again after the device was let go");
    drop(again);
    let after_again = let_go.load(Ordering::SeqCst);
    assert_eq!(after_again, after_second + 2);
    decoders.all_closed();
    assert_eq!(let_go.load(Ordering::SeqCst), after_again + 1);
    assert_eq!(device_released.load(Ordering::SeqCst), 2);
}

#[test]
fn nfr3_the_decoder_libraries_go_with_back_to_back_calls_and_no_wait() {
    let started = std::time::Instant::now();
    let mut calls = 0;
    free_unused_libraries(|| calls += 1);
    // One call makes a library a candidate, the next frees it; no timer between them.
    assert_eq!(calls, UNLOAD_CALLS);
    assert_eq!(UNLOAD_CALLS, 2);
    assert!(started.elapsed() < std::time::Duration::from_millis(100));
}

/// Writes the bits of an H.264 NAL unit's payload, most significant first.
#[cfg(windows)]
#[derive(Default)]
struct Bits {
    bits: Vec<bool>,
}

#[cfg(windows)]
impl Bits {
    fn u(&mut self, count: u32, value: u32) {
        for shift in (0..count).rev() {
            self.bits.push((value >> shift) & 1 == 1);
        }
    }

    /// An unsigned Exp-Golomb code, ue(v).
    fn ue(&mut self, value: u32) {
        let code = value + 1;
        let len = 32 - code.leading_zeros();
        self.u(len - 1, 0);
        self.u(len, code);
    }

    /// A signed Exp-Golomb code, se(v).
    fn se(&mut self, value: i32) {
        let mapped = if value > 0 {
            2 * value as u32 - 1
        } else {
            2 * value.unsigned_abs()
        };
        self.ue(mapped);
    }

    /// The NAL unit with its start code: the header byte, then the payload with its stop bit,
    /// byte aligned, with an emulation prevention byte wherever two zero bytes would be
    /// followed by one of 0 to 3.
    fn nal(mut self, header: u8) -> Vec<u8> {
        self.bits.push(true);
        while self.bits.len() % 8 != 0 {
            self.bits.push(false);
        }
        let mut out = vec![0, 0, 0, 1, header];
        let mut zeros = 0;
        for byte in self.bits.chunks(8) {
            let byte = byte
                .iter()
                .fold(0u8, |acc, &bit| (acc << 1) | u8::from(bit));
            if zeros >= 2 && byte <= 3 {
                out.push(3);
                zeros = 0;
            }
            out.push(byte);
            zeros = if byte == 0 { zeros + 1 } else { 0 };
        }
        out
    }
}

/// The picture of [`short_stream`], in macroblocks.
#[cfg(windows)]
const STREAM_MBS: (u32, u32) = (20, 15);

/// A short H.264 stream as Android's extractor hands it to a decoder: its SPS and PPS as two
/// codec configuration packets, then an IDR picture and `p_frames` P pictures, each an access
/// unit in Annex B. 320x240, Main profile at level 5.1 with VUI declaring zero reordering
/// (`max_num_reorder_frames = 0`): without low latency, Windows' H.264 decoder still holds 11
/// frames in its internal pipeline (so a 10-picture stream gives none before a drain); with low
/// latency enabled it outputs pictures right away. Every picture is mid grey: the IDR picture
/// predicts each macroblock from its neighbours (128 at the edges) with no residual, and each
/// P picture skips every macroblock.
#[cfg(windows)]
fn short_stream(p_frames: u32) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
    let (width_mbs, height_mbs) = STREAM_MBS;
    let mut sps = Bits::default();
    sps.u(8, 77); // profile_idc: Main
    sps.u(8, 0); // constraint flags
    sps.u(8, 51); // level_idc: 5.1
    sps.ue(0); // seq_parameter_set_id
    sps.ue(0); // log2_max_frame_num_minus4: frame_num in 4 bits
    sps.ue(0); // pic_order_cnt_type
    sps.ue(4); // log2_max_pic_order_cnt_lsb_minus4: 8 bits
    sps.ue(1); // max_num_ref_frames
    sps.u(1, 0); // gaps_in_frame_num_value_allowed_flag
    sps.ue(width_mbs - 1);
    sps.ue(height_mbs - 1);
    sps.u(1, 1); // frame_mbs_only_flag
    sps.u(1, 1); // direct_8x8_inference_flag
    sps.u(1, 0); // frame_cropping_flag
    sps.u(1, 1); // vui_parameters_present_flag
    sps.u(1, 0); // aspect_ratio_info_present_flag
    sps.u(1, 0); // overscan_info_present_flag
    sps.u(1, 0); // video_signal_type_present_flag
    sps.u(1, 0); // chroma_loc_info_present_flag
    sps.u(1, 0); // timing_info_present_flag
    sps.u(1, 0); // nal_hrd_parameters_present_flag
    sps.u(1, 0); // vcl_hrd_parameters_present_flag
    sps.u(1, 0); // pic_struct_present_flag
    sps.u(1, 1); // bitstream_restriction_flag
    sps.u(1, 1); // motion_vectors_over_pic_boundaries_flag
    sps.ue(0); // max_bytes_per_pic_denom
    sps.ue(0); // max_bits_per_mb_denom
    sps.ue(10); // log2_max_mv_length_horizontal
    sps.ue(10); // log2_max_mv_length_vertical
    sps.ue(0); // max_num_reorder_frames
    sps.ue(1); // max_dec_frame_buffering

    let mut pps = Bits::default();
    pps.ue(0); // pic_parameter_set_id
    pps.ue(0); // seq_parameter_set_id
    pps.u(1, 0); // entropy_coding_mode_flag: CAVLC
    pps.u(1, 0); // bottom_field_pic_order_in_frame_present_flag
    pps.ue(0); // num_slice_groups_minus1
    pps.ue(0); // num_ref_idx_l0_default_active_minus1
    pps.ue(0); // num_ref_idx_l1_default_active_minus1
    pps.u(1, 0); // weighted_pred_flag
    pps.u(2, 0); // weighted_bipred_idc
    pps.se(0); // pic_init_qp_minus26
    pps.se(0); // pic_init_qs_minus26
    pps.se(0); // chroma_qp_index_offset
    pps.u(1, 0); // deblocking_filter_control_present_flag
    pps.u(1, 0); // constrained_intra_pred_flag
    pps.u(1, 0); // redundant_pic_cnt_present_flag

    let mut idr = Bits::default();
    idr.ue(0); // first_mb_in_slice
    idr.ue(7); // slice_type: I, every slice of the picture
    idr.ue(0); // pic_parameter_set_id
    idr.u(4, 0); // frame_num
    idr.ue(0); // idr_pic_id
    idr.u(8, 0); // pic_order_cnt_lsb
    idr.u(1, 0); // no_output_of_prior_pics_flag
    idr.u(1, 0); // long_term_reference_flag
    idr.se(0); // slice_qp_delta
    for _ in 0..width_mbs * height_mbs {
        idr.ue(3); // mb_type: I_16x16_2_0_0, DC prediction, no coded residual
        idr.ue(0); // intra_chroma_pred_mode: DC
        idr.se(0); // mb_qp_delta
        idr.u(1, 1); // coeff_token of the luma DC block: no coefficients (nC 0)
    }

    let mut frames = vec![idr.nal(0x65)];
    for n in 1..=p_frames {
        let mut p = Bits::default();
        p.ue(0); // first_mb_in_slice
        p.ue(5); // slice_type: P, every slice of the picture
        p.ue(0); // pic_parameter_set_id
        p.u(4, n % 16); // frame_num
        p.u(8, (2 * n) % 256); // pic_order_cnt_lsb
        p.u(1, 0); // num_ref_idx_active_override_flag
        p.u(1, 0); // ref_pic_list_modification_flag_l0
        p.u(1, 0); // adaptive_ref_pic_marking_mode_flag
        p.se(0); // slice_qp_delta
        p.ue(width_mbs * height_mbs); // mb_skip_run: every macroblock
        frames.push(p.nal(0x41));
    }
    (vec![sps.nal(0x67), pps.nal(0x68)], frames)
}

#[cfg(windows)]
#[test]
fn pr4_a_short_h264_stream_gives_its_pictures_before_its_picture_buffer_fills() {
    use dsa_host_core::video::{Packet, VideoDecoders};
    use dsa_host_windows::video_decoder::MediaFoundationDecoders;

    // Fewer packets than the framework lets in while no picture has come back (about 15),
    // and than the decoder's picture buffer holds (16).
    const PICTURES: u32 = 10;
    let decoders = MediaFoundationDecoders::lazy(Box::new(|_: &str| {}), Box::new(|| {}));
    let mut decoder = match decoders.open(Codec::H264, 320, 240) {
        Ok(decoder) => decoder,
        Err(why) => {
            eprintln!("skipped: this machine decodes no H.264 on a GPU ({why})");
            return;
        }
    };
    let (config, frames) = short_stream(PICTURES - 1);
    let mut id = 0;
    for data in config {
        let pictures = decoder
            .decode(Packet {
                id,
                data,
                codec_config: true,
                timestamp_us: 0,
            })
            .expect("the decoder takes the parameter sets");
        assert!(pictures.is_empty(), "parameter sets are no picture");
        id += 1;
    }
    let first_frame = id;
    let mut pictures = Vec::new();
    for (n, data) in frames.into_iter().enumerate() {
        let came = decoder
            .decode(Packet {
                id,
                data,
                codec_config: false,
                timestamp_us: n as i64 * 33_333,
            })
            .expect("the decoder takes each picture");
        pictures.extend(came);
        id += 1;
    }
    // Before any drain: the app sends no more packets until pictures come back, so a decoder
    // that holds them until its picture buffer is full gives none, and the video stays black.
    // A decoder in low latency keeps at most the two or three in its own pipeline.
    assert!(
        pictures.len() + 3 >= PICTURES as usize,
        "{} of {PICTURES} pictures came out before the end of the stream",
        pictures.len()
    );
    pictures.extend(decoder.drain().expect("the decoder drains"));
    let ids: Vec<u64> = pictures.iter().map(|p| p.id).collect();
    let expected: Vec<u64> = (first_frame..first_frame + u64::from(PICTURES)).collect();
    assert_eq!(
        ids, expected,
        "each packet gives its picture once, in order"
    );
    for picture in &pictures {
        assert_eq!((picture.width, picture.height), (320, 240));
        let luma = picture.nv12[0];
        let chroma = picture.nv12[(picture.stride * picture.height) as usize];
        assert!(
            (120..=136).contains(&luma) && (120..=136).contains(&chroma),
            "picture {} is grey (luma {luma}, chroma {chroma})",
            picture.id
        );
    }
}

#[test]
fn pr4_a_packet_goes_to_the_decoder_with_its_presentation_time() {
    let mut times = PacketTimes::default();
    // In the order they are decoded: the last of them is presented between the others.
    assert_eq!(times.add(7, 0), 0);
    assert_eq!(times.add(8, 66_666), 666_660);
    assert_eq!(times.add(9, 33_333), 333_330);
    assert_eq!(times.take(0), Some(7));
    assert_eq!(times.take(333_330), Some(9));
    assert_eq!(times.take(666_660), Some(8));
    assert_eq!(times.take(666_660), None, "a packet gives one picture");
}

#[test]
fn pr4_packets_with_the_same_presentation_time_are_told_apart() {
    let mut times = PacketTimes::default();
    let given: Vec<i64> = (0..30).map(|id| times.add(id, 0)).collect();
    for (id, time) in given.into_iter().enumerate() {
        assert_eq!(times.take(time), Some(id as u64));
    }
    // Times at the ends of what an app can give stay apart too.
    for edge in [i64::MIN, i64::MAX] {
        let (a, b) = (times.add(100, edge), times.add(101, edge));
        assert_eq!((times.take(a), times.take(b)), (Some(100), Some(101)));
    }
}

#[test]
fn pr4_packets_that_gave_no_picture_do_not_pile_up() {
    let mut times = PacketTimes::default();
    let first = times.add(0, 0);
    for id in 1..=MAX_PENDING as u64 {
        times.add(id, id as i64 * 33_333);
    }
    assert_eq!(times.take(first), None, "the oldest made room");
    times.clear();
    assert_eq!(times.take(333_330), None, "a flush forgets them");
}

/// The access units of an HEVC stream that starts each with an access unit delimiter.
#[cfg(windows)]
fn hevc_access_units(stream: &[u8]) -> Vec<Vec<u8>> {
    const DELIMITER: u8 = 35;
    let starts: Vec<usize> = (0..stream.len().saturating_sub(4))
        .filter(|&at| stream[at..].starts_with(&[0, 0, 0, 1]) && stream[at + 4] >> 1 == DELIMITER)
        .collect();
    starts
        .iter()
        .enumerate()
        .map(|(n, &at)| stream[at..starts.get(n + 1).copied().unwrap_or(stream.len())].to_vec())
        .collect()
}

/// 24 grey pictures of 320x240, each 8 lighter than the one shown before it (from 32), with 4
/// B pictures between two others, so they are decoded in another order than they are shown.
#[cfg(windows)]
const B_FRAMES: &[u8] = include_bytes!("data/hevc_b_frames.hevc");

/// When each packet of [`B_FRAMES`] is shown, in pictures from the start.
#[cfg(windows)]
const B_FRAMES_SHOWN: [u64; 24] = [
    0, 5, 3, 1, 2, 4, 10, 8, 6, 7, 9, 15, 13, 11, 12, 14, 20, 18, 16, 17, 19, 23, 22, 21,
];

#[cfg(windows)]
#[test]
fn pr4_an_hevc_stream_with_b_frames_gives_each_packet_its_own_picture() {
    use dsa_host_core::video::{Packet, VideoDecoders};
    use dsa_host_windows::video_decoder::MediaFoundationDecoders;

    let decoders = MediaFoundationDecoders::lazy(Box::new(|_: &str| {}), Box::new(|| {}));
    let mut decoder = match decoders.open(Codec::Hevc, 320, 240) {
        Ok(decoder) => decoder,
        Err(why) => {
            eprintln!("skipped: this machine decodes no HEVC on a GPU ({why})");
            return;
        }
    };
    let packets = hevc_access_units(B_FRAMES);
    assert_eq!(packets.len(), B_FRAMES_SHOWN.len());
    // Twice, with a flush between: a seek back to the start gives the same times again.
    for round in 0..2u64 {
        let first = round * 100;
        let mut pictures = Vec::new();
        for (n, data) in packets.iter().enumerate() {
            pictures.extend(
                decoder
                    .decode(Packet {
                        id: first + n as u64,
                        data: data.clone(),
                        codec_config: false,
                        timestamp_us: B_FRAMES_SHOWN[n] as i64 * 33_333,
                    })
                    .expect("the decoder takes each picture"),
            );
        }
        pictures.extend(decoder.drain().expect("the decoder drains"));
        decoder.flush();
        let shown: Vec<u64> = pictures
            .iter()
            .map(|picture| B_FRAMES_SHOWN[(picture.id - first) as usize])
            .collect();
        assert_eq!(shown, (0..24).collect::<Vec<u64>>(), "in order, none lost");
        for (picture, shown) in pictures.iter().zip(shown) {
            let luma = i64::from(picture.nv12[0]);
            assert!(
                (luma - (32 + 8 * shown as i64)).abs() <= 3,
                "the picture shown at {shown} is another one (luma {luma})"
            );
        }
    }
}
