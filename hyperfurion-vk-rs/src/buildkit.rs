//! Pure helpers for the speech build. Tested here so the build script does
//! not grow an untested copy of the same decisions.

pub fn sha256(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut state = [
        0x6a09e667u32, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).saturating_mul(8);
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in message.chunks(64) {
        let mut words = [0u32; 64];
        for index in 0..16 {
            let at = index * 4;
            words[index] = u32::from_be_bytes([chunk[at], chunk[at + 1], chunk[at + 2], chunk[at + 3]]);
        }
        for index in 16..64 {
            let s0 = words[index - 15].rotate_right(7) ^ words[index - 15].rotate_right(18) ^ (words[index - 15] >> 3);
            let s1 = words[index - 2].rotate_right(17) ^ words[index - 2].rotate_right(19) ^ (words[index - 2] >> 10);
            words[index] = words[index - 16].wrapping_add(s0).wrapping_add(words[index - 7]).wrapping_add(s1);
        }
        let mut working = state;
        for index in 0..64 {
            let s1 = working[4].rotate_right(6) ^ working[4].rotate_right(11) ^ working[4].rotate_right(25);
            let choose = (working[4] & working[5]) ^ (!working[4] & working[6]);
            let t1 = working[7].wrapping_add(s1).wrapping_add(choose).wrapping_add(K[index]).wrapping_add(words[index]);
            let s0 = working[0].rotate_right(2) ^ working[0].rotate_right(13) ^ working[0].rotate_right(22);
            let majority = (working[0] & working[1]) ^ (working[0] & working[2]) ^ (working[1] & working[2]);
            let t2 = s0.wrapping_add(majority);
            working[7] = working[6];
            working[6] = working[5];
            working[5] = working[4];
            working[4] = working[3].wrapping_add(t1);
            working[3] = working[2];
            working[2] = working[1];
            working[1] = working[0];
            working[0] = t1.wrapping_add(t2);
        }
        for index in 0..8 {
            state[index] = state[index].wrapping_add(working[index]);
        }
    }
    let mut hex = String::with_capacity(64);
    for word in state {
        hex.push_str(&format!("{word:08x}"));
    }
    hex
}

pub fn env_or_empty(value: Result<String, std::env::VarError>) -> String {
    match value {
        Ok(text) => text,
        Err(_) => String::new(),
    }
}

pub fn or_empty(value: Option<&str>) -> &str {
    match value {
        Some(text) => text,
        None => "",
    }
}

pub fn bytes_as_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub fn non_empty(text: &str) -> bool {
    !text.is_empty()
}

pub fn checksum_matches(got: &str, expected: &str) -> bool {
    got == expected
}

pub fn command_failed(success: bool) -> bool {
    !success
}

pub fn needs_unpack(cmake_lists_present: bool) -> bool {
    !cmake_lists_present
}

pub fn is_msvc_cl(target: &str, compiler: &str) -> bool {
    target.contains("windows") && compiler.to_ascii_lowercase().contains("cl")
}

pub fn is_speech_archive(name: &str) -> bool {
    let archive = name.ends_with(".a") || name.ends_with(".lib");
    let ours = name.contains("whisper") || name.contains("ggml");
    archive && ours && !name.contains("cmake")
}

pub fn link_rank(name: &str) -> u8 {
    if name.contains("whisper") {
        0
    } else if name.contains("ggml-cpu") {
        1
    } else if name.contains("ggml-base") {
        2
    } else if name.contains("ggml") {
        3
    } else {
        4
    }
}

pub fn path_text<'a>(text: Option<&'a str>) -> &'a str {
    match text {
        Some(text) => text,
        None => ".",
    }
}

pub fn host_source(target: &str) -> Result<&'static str, String> {
    if target.contains("linux") {
        Ok("native/linux_host.c")
    } else if target.contains("apple") {
        Ok("native/macos_host.c")
    } else if target.contains("windows") {
        Ok("native/windows_host.c")
    } else {
        Err(format!("unsupported target {target}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_known_vectors() {
        assert_eq!(
            sha256(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(sha256(b"abc"), sha256(b"abc"));
        assert_ne!(sha256(b"abc"), sha256(b"abd"));
    }

    #[test]
    fn checksum_and_command_status_are_exact() {
        assert_eq!(env_or_empty(Ok("linux".to_string())), "linux");
        assert_eq!(env_or_empty(Err(std::env::VarError::NotPresent)), "");
        assert_eq!(or_empty(Some("libwhisper.a")), "libwhisper.a");
        assert_eq!(or_empty(None), "");
        assert_eq!(bytes_as_text(b"hi"), "hi");
        assert!(bytes_as_text(&[0xff]).contains('\u{FFFD}'));
        assert!(!non_empty(""));
        assert!(!checksum_matches("abc", "abd"));
        assert!(command_failed(false));
        assert!(!command_failed(true));
        assert!(needs_unpack(false));
        assert!(!needs_unpack(true));
    }

    #[test]
    fn compiler_and_archive_selection() {
        assert!(is_msvc_cl("x86_64-pc-windows-msvc", "cl.exe"));
        assert!(!is_msvc_cl("x86_64-unknown-linux-gnu", "cl"));
        assert!(!is_msvc_cl("x86_64-pc-windows-msvc", "gcc"));
        assert!(is_speech_archive("libwhisper.a"));
        assert!(is_speech_archive("libggml-cpu.a"));
        assert!(is_speech_archive("whisper.lib"));
        assert!(!is_speech_archive("libfoo.a"));
        assert!(!is_speech_archive("libwhisper.so"));
        assert!(!is_speech_archive("cmake_install.cmake"));
        assert!(!is_speech_archive("readme.txt"));
        assert_eq!(link_rank("libwhisper.a"), 0);
        assert_eq!(link_rank("libggml-cpu.a"), 1);
        assert_eq!(link_rank("libggml-base.a"), 2);
        assert_eq!(link_rank("libggml.a"), 3);
        assert_eq!(host_source("x86_64-unknown-linux-gnu").expect("linux"), "native/linux_host.c");
        assert_eq!(host_source("aarch64-apple-darwin").expect("mac"), "native/macos_host.c");
        assert_eq!(host_source("x86_64-pc-windows-msvc").expect("win"), "native/windows_host.c");
        assert_eq!(path_text(Some("archive.tar.gz")), "archive.tar.gz");
        assert_eq!(path_text(None), ".");
    }
}
