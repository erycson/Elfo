//! SHA-256 pelo BCrypt do Windows (sem dependência nova).

use windows_sys::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};

/// O SHA-256 de `data`, em hexadecimal minúsculo.
pub fn hex(data: &[u8]) -> String {
    let mut output = [0u8; 32];
    // O BCrypt recebe o tamanho em u32: recusa em vez de truncar.
    assert!(u32::try_from(data.len()).is_ok(), "bloco acima de 4 GiB");
    // SAFETY: entrada e saída válidas, com os tamanhos informados; handle pseudo do algoritmo.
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
    assert!(st >= 0, "BCryptHash falhou: {st:#x}");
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
