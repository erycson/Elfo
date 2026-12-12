//! SHA-256 through the Windows BCrypt API (no new dependency).

use windows_sys::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};

/// The SHA-256 of `data`, as lowercase hexadecimal.
pub fn hex(data: &[u8]) -> String {
    let mut output = [0u8; 32];
    // BCrypt takes the length as a u32: refuse instead of truncating.
    assert!(u32::try_from(data.len()).is_ok(), "block larger than 4 GiB");
    // SAFETY: input and output are valid for the given sizes; the algorithm handle is a pseudo handle.
    let st = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            std::ptr::null(),
            0,
            data.as_ptr(),
            data.len() as u32,
            output.as_mut_ptr(),
            32,
        )
    };
    assert!(st >= 0, "BCryptHash failed: {st:#x}");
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
    }
}
