use std::fmt::Write as _;
use std::io::Read as _;
use std::path::Path;
use std::ptr::null;

use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_SHA256_ALGORITHM, BCryptCloseAlgorithmProvider, BCryptHash,
    BCryptOpenAlgorithmProvider,
};

pub(crate) fn hash_bytes(bytes: &[u8]) -> Result<[u8; 32], String> {
    // BCryptHash takes a 32-bit length; a larger buffer would silently hash
    // the wrong amount. The download cap keeps this far below the limit, but
    // fail loudly instead of verifying garbage.
    if bytes.len() > u32::MAX as usize {
        return Err("the input is too large for a single BCryptHash call".into());
    }
    let mut algorithm: BCRYPT_ALG_HANDLE = std::ptr::null_mut();
    let status =
        // SAFETY: &mut algorithm is a valid out-pointer; the algorithm id is a static literal; the
        // handle is closed below on every path after a successful open.
        unsafe { BCryptOpenAlgorithmProvider(&mut algorithm, BCRYPT_SHA256_ALGORITHM, null(), 0) };
    if status < 0 {
        return Err(format!(
            "could not open the SHA-256 provider (NTSTATUS {:#010x})",
            status as u32
        ));
    }

    let mut digest = [0u8; 32];
    // SAFETY: open succeeded (checked above); length is at most u32::MAX (guard at the top); the
    // digest buffer is exactly 32 bytes; a null/0 hash-object is BCryptHash's documented one-shot form.
    let status = unsafe {
        BCryptHash(
            algorithm,
            null(),
            0,
            bytes.as_ptr(),
            bytes.len() as u32,
            digest.as_mut_ptr(),
            digest.len() as u32,
        )
    };
    // SAFETY: the algorithm handle is open at this point on every path and is closed exactly once
    // here.
    let close_status = unsafe { BCryptCloseAlgorithmProvider(algorithm, 0) };
    if status < 0 {
        return Err(format!(
            "could not hash the data (NTSTATUS {:#010x})",
            status as u32
        ));
    }
    if close_status < 0 {
        return Err(format!(
            "could not close the SHA-256 provider (NTSTATUS {:#010x})",
            close_status as u32
        ));
    }
    Ok(digest)
}

/// Hashes a file only when it fits within `max_bytes`. The length comes from
/// a capped read (one sentinel byte past the cap), never from trusting
/// metadata alone, so a file swapped or grown after any check still cannot
/// force an unbounded allocation.
pub(crate) fn hash_file(path: &Path, max_bytes: u64) -> Result<[u8; 32], String> {
    let file =
        std::fs::File::open(path).map_err(|error| format!("could not read {path:?}: {error}"))?;
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| format!("could not read {path:?}: {error}"))?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!(
            "file {path:?} exceeds the {max_bytes}-byte hash limit"
        ));
    }
    hash_bytes(&bytes)
}

pub(crate) fn to_hex(hash: &[u8; 32]) -> String {
    let mut text = String::with_capacity(64);
    for byte in hash {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

#[cfg(test)]
mod tests {
    #[test]
    fn hashes_known_vectors() {
        assert_eq!(
            super::to_hex(&super::hash_bytes(b"abc").unwrap()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            super::to_hex(&super::hash_bytes(b"").unwrap()),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn hash_file_rejects_oversized() {
        let path =
            std::env::temp_dir().join(format!("hiyodyna-sha-big-{}.bin", std::process::id()));
        std::fs::write(&path, b"abc").unwrap();
        assert!(super::hash_file(&path, 2).is_err());
        assert!(super::hash_file(&path, 3).is_ok());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn hashes_a_file() {
        let path = std::env::temp_dir().join(format!("hiyodyna-sha-{}.bin", std::process::id()));
        std::fs::write(&path, b"abc").unwrap();
        assert_eq!(
            super::hash_file(&path, 1024).unwrap(),
            super::hash_bytes(b"abc").unwrap()
        );
        let _ = std::fs::remove_file(path);
    }
}
