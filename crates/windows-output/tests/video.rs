#![cfg(windows)]

use std::time::Duration;

use playback_core::{
    ColorMatrix, ColorRange, PixelFormat, Renderer, VideoData, VideoFormat, VideoFrame, VideoPlane,
};
use windows_output::{Readback, VideoOutput};

#[test]
fn warp_reads_all_sdr_matrix_range_combinations_and_resizes() {
    let mut output = VideoOutput::warp(320, 240, "Video readback").unwrap();
    let cases = [
        (ColorMatrix::Bt601, ColorRange::Limited, [19, 54, 198, 255]),
        (ColorMatrix::Bt601, ColorRange::Full, [30, 62, 189, 255]),
        (ColorMatrix::Bt709, ColorRange::Limited, [15, 66, 211, 255]),
        (ColorMatrix::Bt709, ColorRange::Full, [27, 72, 200, 255]),
        (ColorMatrix::Bt2020, ColorRange::Limited, [14, 57, 204, 255]),
        (ColorMatrix::Bt2020, ColorRange::Full, [26, 64, 193, 255]),
    ];
    for (matrix, range, expected) in cases {
        let frame = planar_frame(matrix, range);
        let snapshot = output.present_with_readback(&frame).unwrap().unwrap();
        assert_eq!((snapshot.width, snapshot.height), (320, 240));
        // The left chroma sample is colored and the right sample is neutral.
        assert_eq!(pixel(&snapshot, 80, 80), expected, "{matrix:?} {range:?}");
        assert_eq!(pixel(&snapshot, 240, 80), [214, 214, 214, 255]);
        assert_eq!(pixel(&snapshot, 240, 160), [0, 0, 0, 255]);
        assert_eq!(pixel(&snapshot, 0, 0), [0, 0, 0, 255]);
    }

    output.resize(400, 240).unwrap();
    output.pump().unwrap();
    assert_eq!(output.surface_size(), (400, 240));
    let frame = planar_frame(ColorMatrix::Bt709, ColorRange::Limited);
    let snapshot = output.present_with_readback(&frame).unwrap().unwrap();
    assert_eq!((snapshot.width, snapshot.height), (400, 240));
    assert_eq!(snapshot.bgra.len(), 400 * 240 * 4);
    assert_eq!(pixel(&snapshot, 100, 80), [15, 66, 211, 255]);
    assert_eq!(pixel(&snapshot, 300, 80), [214, 214, 214, 255]);
    assert_eq!(pixel(&snapshot, 100, 10), [0, 0, 0, 255]);
}

#[test]
fn warp_reads_odd_nv12_with_padding_and_rgba_with_swapped_channels() {
    let mut output = VideoOutput::warp(320, 240, "Video planes").unwrap();
    let frame = VideoFrame {
        timestamp: Duration::ZERO,
        format: VideoFormat {
            width: 3,
            height: 3,
            pixel_format: PixelFormat::Nv12,
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Full,
        },
        data: VideoData::Cpu(vec![
            VideoPlane {
                width: 3,
                height: 3,
                stride: 5,
                bytes: vec![96, 96, 10, 0, 0, 96, 96, 20, 0, 0, 30, 30, 40],
            },
            VideoPlane {
                width: 2,
                height: 2,
                stride: 7,
                bytes: vec![91, 194, 128, 128, 0, 0, 0, 128, 128, 128, 128],
            },
        ]),
    };
    let snapshot = output.present_with_readback(&frame).unwrap().unwrap();
    assert_eq!(pixel(&snapshot, 80, 40), [27, 72, 200, 255]);
    assert_eq!(pixel(&snapshot, 250, 120), [20, 20, 20, 255]);
    assert_eq!(pixel(&snapshot, 80, 200), [30, 30, 30, 255]);
    assert_eq!(pixel(&snapshot, 250, 200), [40, 40, 40, 255]);

    let rgba = VideoFrame {
        timestamp: Duration::ZERO,
        format: VideoFormat {
            width: 1,
            height: 1,
            pixel_format: PixelFormat::Rgba8,
            ..frame.format
        },
        data: VideoData::Cpu(vec![VideoPlane {
            width: 1,
            height: 1,
            stride: 8,
            bytes: vec![9, 12, 16, 255],
        }]),
    };
    let snapshot = output.present_with_readback(&rgba).unwrap().unwrap();
    assert_eq!(pixel(&snapshot, 160, 120), [16, 12, 9, 255]);
}

fn pixel(image: &Readback, x: usize, y: usize) -> [u8; 4] {
    let start = (y * image.width as usize + x) * 4;
    image.bgra[start..start + 4].try_into().unwrap()
}

fn planar_frame(matrix: ColorMatrix, range: ColorRange) -> VideoFrame {
    let (light, dark) = match range {
        ColorRange::Limited => (200, 16),
        ColorRange::Full => (214, 0),
    };
    VideoFrame {
        timestamp: Duration::ZERO,
        format: VideoFormat {
            width: 4,
            height: 2,
            pixel_format: PixelFormat::Yuv420p,
            matrix,
            range,
        },
        data: VideoData::Cpu(vec![
            VideoPlane {
                width: 4,
                height: 2,
                stride: 6,
                bytes: vec![96, 96, light, light, 0, 0, 96, 96, dark, dark],
            },
            VideoPlane {
                width: 2,
                height: 1,
                stride: 3,
                bytes: vec![91, 128],
            },
            VideoPlane {
                width: 2,
                height: 1,
                stride: 4,
                bytes: vec![194, 128],
            },
        ]),
    }
}

#[test]
fn persistent_host_window_fullscreen_and_input_survive_session_boundaries() {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        PostMessageW, WM_COMMAND, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEWHEEL,
    };
    use windows_surface::WindowEvent;
    let mut output = VideoOutput::warp(320, 240, "Interactive host").unwrap();
    output.window().enable_player_menu().unwrap();
    assert!(output.window().enable_player_menu().is_err());
    output.window().set_title("Unicode file — 播放").unwrap();
    assert!(output.window().set_title("bad\0title").is_err());
    let frame = planar_frame(ColorMatrix::Bt709, ColorRange::Limited);
    output.present(&frame).unwrap();
    let hwnd = output.window().handle();
    // SAFETY: The live handle belongs to this test thread; scalar keyboard
    // messages contain no borrowed pointers and are consumed by its pump.
    unsafe {
        PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(0x20), LPARAM(0)).unwrap();
        PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(0x20), LPARAM(1 << 30)).unwrap();
        PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(0x4f), LPARAM(0)).unwrap();
        PostMessageW(Some(hwnd), WM_MOUSEWHEEL, WPARAM(120 << 16), LPARAM(0)).unwrap();
        PostMessageW(Some(hwnd), WM_LBUTTONUP, WPARAM(0), LPARAM(20 | (30 << 16))).unwrap();
    }
    output.pump().unwrap();
    assert_eq!(
        output.window().take_events(),
        [
            WindowEvent::Key(0x20),
            WindowEvent::Wheel(120),
            WindowEvent::Click { x: 20, y: 30 },
            WindowEvent::Key(0x4f)
        ]
    );
    assert!(output.window().take_events().is_empty());
    output.window_mut().toggle_fullscreen().unwrap();
    output.pump().unwrap();
    output.window_mut().toggle_fullscreen().unwrap();
    output.pump().unwrap();
    output.resize(400, 300).unwrap();
    output.flush().unwrap();
    output.pump().unwrap();
    output.present(&frame).unwrap();
    assert_eq!(output.window().handle(), hwnd);
    assert_eq!(output.surface_size(), (400, 300));
}
