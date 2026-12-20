//! A full-resolution copy of a minimized window, kept compressed for the
//! last frame of its restore (issue #138).
//!
//! The genie flies a window back out of the dock from a copy at half its
//! resolution: in motion that softness does not show. Its last frame does:
//! it stays up, still and at full size, while the real window repaints
//! underneath, and it looked blurry. That frame shows this copy instead.
//! Compressed without loss it takes a fraction of the window's pixels, and it
//! is unpacked on a worker while the genie flies.

use std::{
    io::Cursor,
    sync::{
        Arc,
        mpsc::{Receiver, channel},
    },
    thread,
};

use muelle_shell::icons::IconImage;

/// `image` compressed without loss, its bytes (BGRA) stored as they are.
pub(super) fn pack(image: &IconImage) -> Option<Arc<[u8]>> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&image.bgra).ok()?;
    writer.finish().ok()?;
    Some(bytes.into())
}

/// The image [`pack`] compressed.
pub(super) fn unpack(bytes: &[u8]) -> Option<IconImage> {
    let mut reader = png::Decoder::new(Cursor::new(bytes)).read_info().ok()?;
    let mut bgra = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut bgra).ok()?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return None;
    }
    bgra.truncate(info.buffer_size());
    Some(IconImage {
        width: info.width,
        height: info.height,
        bgra,
    })
}

/// Unpacks `bytes` on a worker; the image (or `None`) arrives on the receiver.
pub(super) fn unpack_later(bytes: Arc<[u8]>) -> Option<Receiver<Option<IconImage>>> {
    let (sender, receiver) = channel();
    thread::Builder::new()
        .name("muelle-genie-copy".into())
        .spawn(move || {
            let _ = sender.send(unpack(&bytes));
        })
        .ok()?;
    Some(receiver)
}

#[cfg(test)]
mod tests {
    use super::*;

    type Outcome = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn a_packed_window_comes_back_byte_for_byte() -> Outcome {
        let (width, height) = (37, 5);
        let bgra = (0..width * height * 4)
            .map(|i| (i * 7 % 256) as u8)
            .collect();
        let image = IconImage {
            width,
            height,
            bgra,
        };
        let packed = pack(&image).ok_or("not packed")?;
        let worker = unpack_later(Arc::clone(&packed)).ok_or("no worker")?;
        assert_eq!(unpack(&packed).as_ref(), Some(&image));
        assert_eq!(worker.recv()?, Some(image));
        assert_eq!(unpack(b"not a png"), None);
        Ok(())
    }

    /// Measures a real screen: how small the copy is and how long it takes.
    #[test]
    #[ignore = "copies the screen; run explicitly, in release, to measure"]
    fn native_a_screen_copy_packs_small_and_fast() -> Outcome {
        use windows::Win32::Foundation::RECT;
        let image = muelle_shell::screen::capture(RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        })
        .ok_or("no screen copy")?;
        let started = std::time::Instant::now();
        let packed = pack(&image).ok_or("not packed")?;
        let packing = started.elapsed();
        let started = std::time::Instant::now();
        let unpacked = unpack(&packed).ok_or("not unpacked")?;
        let unpacking = started.elapsed();
        println!(
            "{}x{}: {} KB raw, {} KB packed, pack {packing:?}, unpack {unpacking:?}",
            image.width,
            image.height,
            image.bgra.len() / 1024,
            packed.len() / 1024,
        );
        assert_eq!(unpacked, image);
        Ok(())
    }
}
