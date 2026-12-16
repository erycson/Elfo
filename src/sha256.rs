//! SHA-256 through the Windows BCrypt API (no new dependency).

use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_SHA256_ALG_HANDLE, BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData,
};

/// The SHA-256 of `data`, as lowercase hexadecimal.
pub fn hex(data: &[u8]) -> String {
    // BCrypt takes each length as a u32, and a layer may be larger than that.
    digest(data.chunks(1 << 30))
}

fn digest<'a>(chunks: impl Iterator<Item = &'a [u8]>) -> String {
    let mut output = [0u8; 32];
    let mut hash = std::ptr::null_mut();
    // SAFETY: the hash lives from its creation to its destruction, every buffer is valid for the
    // size given with it, and the algorithm handle is a pseudo handle.
    unsafe {
        let st = BCryptCreateHash(
            BCRYPT_SHA256_ALG_HANDLE,
            &mut hash,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
            0,
            0,
        );
        assert!(st >= 0, "BCryptCreateHash failed: {st:#x}");
        for chunk in chunks {
            let st = BCryptHashData(hash, chunk.as_ptr(), chunk.len() as u32, 0);
            assert!(st >= 0, "BCryptHashData failed: {st:#x}");
        }
        let st = BCryptFinishHash(hash, output.as_mut_ptr(), 32, 0);
        BCryptDestroyHash(hash);
        assert!(st >= 0, "BCryptFinishHash failed: {st:#x}");
    }
    output.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn known_vectors() {
        assert_eq!(
            super::hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            super::hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // Fed in pieces, as data over 4 GiB is.
        assert_eq!(super::digest(b"abc".chunks(1)), super::hex(b"abc"));
    }
}
