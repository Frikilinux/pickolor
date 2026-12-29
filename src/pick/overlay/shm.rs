//! Anonymous shared-memory files for `wl_shm` buffers.
//!
//! Files are created unlinked so they disappear automatically if the picker is
//! interrupted. No memory mapping is used here: pixels are transferred with
//! positional reads and writes, which keeps the whole crate free of `unsafe`
//! while touching only the damaged rows during pointer movement.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::Path;
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// Creates a read/write shared-memory file of `size` bytes.
///
/// `/dev/shm` is preferred because it is a tmpfs shared with the compositor;
/// `/tmp` is used as a fallback for unusual environments.
///
/// # Errors
///
/// Returns an error when no shared-memory file can be created or resized.
pub fn create_shm_file(size: usize) -> Result<File, String> {
    let size = u64::try_from(size).map_err(|_| "shared-memory buffer is too large".to_owned())?;
    let mut last_error = None;

    for directory in ["/dev/shm", "/tmp"] {
        for _ in 0..8 {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let name = format!("pickolor-{}-{id}", process::id());
            let path = Path::new(directory).join(name);
            match OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(file) => {
                    let _ = fs::remove_file(&path);
                    if let Err(error) = file.set_len(size) {
                        last_error = Some(error);
                        continue;
                    }
                    return Ok(file);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    last_error = Some(error);
                    break;
                }
            }
        }
    }

    Err(match last_error {
        Some(error) => format!("could not create shared-memory file: {error}"),
        None => "could not create shared-memory file".to_owned(),
    })
}

/// Geometry and pixel format of a `wl_shm` buffer.
#[derive(Debug, Clone, Copy)]
pub struct BufferSpec {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: wayland_client::protocol::wl_shm::Format,
}

/// Creates a `wl_shm` pool and buffer backed by `file`.
///
/// The pool is destroyed right after the buffer is created, as allowed by the
/// protocol; the buffer keeps the underlying shared memory alive.
///
/// # Errors
///
/// Returns an error when the dimensions do not fit the protocol's 32-bit
/// fields.
pub fn create_shm_buffer<D>(
    shm: &wayland_client::protocol::wl_shm::WlShm,
    file: &File,
    spec: BufferSpec,
    qh: &wayland_client::QueueHandle<D>,
    udata: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<wayland_client::protocol::wl_buffer::WlBuffer, String>
where
    D: wayland_client::Dispatch<
            wayland_client::protocol::wl_buffer::WlBuffer,
            std::sync::Arc<std::sync::atomic::AtomicBool>,
        > + wayland_client::Dispatch<wayland_client::protocol::wl_shm_pool::WlShmPool, ()>
        + 'static,
{
    use std::os::fd::AsFd;
    use wayland_client::Proxy;

    let width_i32 =
        i32::try_from(spec.width).map_err(|_| "buffer width is too large".to_owned())?;
    let height_i32 =
        i32::try_from(spec.height).map_err(|_| "buffer height is too large".to_owned())?;
    let stride_i32 =
        i32::try_from(spec.stride).map_err(|_| "buffer stride is too large".to_owned())?;
    let size = stride_i32
        .checked_mul(height_i32)
        .ok_or_else(|| "buffer size overflows".to_owned())?;

    let pool = shm.create_pool(file.as_fd(), size, qh, ());
    let buffer = pool.create_buffer(0, width_i32, height_i32, stride_i32, spec.format, qh, udata);
    pool.destroy();
    if buffer.id().is_null() {
        return Err("could not create shared-memory buffer".to_owned());
    }
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom, Write};

    #[test]
    fn creates_unlinked_file_with_requested_size() {
        let mut file = create_shm_file(4096).unwrap();
        assert_eq!(file.metadata().unwrap().len(), 4096);
        file.seek(SeekFrom::Start(16)).unwrap();
        file.write_all(b"pickolor").unwrap();
        file.seek(SeekFrom::Start(16)).unwrap();
        let mut bytes = [0_u8; 8];
        file.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"pickolor");

        let mut second = create_shm_file(8).unwrap();
        let mut existing = Vec::new();
        second.read_to_end(&mut existing).unwrap();
        assert_eq!(existing, vec![0_u8; 8]);
        assert_eq!(second.metadata().unwrap().len(), 8);
    }
}
