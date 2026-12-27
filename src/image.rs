// SPDX-License-Identifier: MIT
//! A dumbfw image: the files in a folder, checked against their `SHA256SUMS`.

use std::fs;

/// Files an image must have to boot on each target reader; the rest is what `SHA256SUMS` lists.
const REQUIRED: [&str; 5] = ["zImage", "rootfs.cpio.uboot", "bread-sama5d3_bi40.dtb", "bread-sama5d3_br20.dtb", "bread-sama5d3_qt40.dtb"];

/// SHA-256 (FIPS 180-4), as `sha256sum` writes it.
pub(crate) fn sha256(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let mut padded = data.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend((data.len() as u64 * 8).to_be_bytes());
    for block in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(block[4 * i..4 * i + 4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            (hh, g, f, e, d, c, b, a) = (g, f, e, d.wrapping_add(t1), c, b, a, t1.wrapping_add(t2));
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *x = x.wrapping_add(y);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

/// The files of an image and their hashes, as its `SHA256SUMS` (`sha256sum` output, `./`
/// allowed) lists them. Only plain names, and the files to boot must be there.
fn sums(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut files: Vec<(String, String)> = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let mut words = line.split_whitespace();
        let (Some(hash), Some(name)) = (words.next(), words.next()) else {
            return Err(format!("SHA256SUMS: odd line {line:?}"));
        };
        let name = name.trim_start_matches('*').trim_start_matches("./");
        let plain = !name.is_empty() && name.len() <= 64 && !name.starts_with('.') && name.bytes().all(|b| b.is_ascii_graphic() && b != b'/' && b != b'\\');
        if !plain || hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("SHA256SUMS: odd line {line:?}"));
        }
        if !files.iter().any(|f| f.0 == name) {
            files.push((name.to_string(), hash.to_ascii_lowercase()));
        }
    }
    match REQUIRED.iter().find(|r| !files.iter().any(|f| f.0 == **r)) {
        Some(r) => Err(format!("{r} not in SHA256SUMS")),
        None => Ok(files),
    }
}

/// Whether `dir` holds a whole image as its `SHA256SUMS` says; its text and hashes if so.
pub fn check(dir: &str, feed: &dyn Fn()) -> Result<(String, Vec<(String, String)>), String> {
    let text = fs::read_to_string(format!("{dir}/SHA256SUMS")).map_err(|e| format!("SHA256SUMS: {e}"))?;
    let sums = sums(&text)?;
    check_files(dir, &sums, feed)?;
    Ok((text, sums))
}

pub(crate) fn check_files(dir: &str, sums: &[(String, String)], feed: &dyn Fn()) -> Result<(), String> {
    for (f, want) in sums {
        let data = fs::read(format!("{dir}/{f}")).map_err(|e| format!("{f}: {e}"))?;
        feed();
        if sha256(&data) != *want {
            return Err(format!("{f} doesn't match SHA256SUMS"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn sha256_known_answers() {
        assert_eq!(sha256(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let two_blocks = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        assert_eq!(sha256(two_blocks), "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");
        assert_eq!(sha256(&[b'a'; 1000]), "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3");
    }

    #[test]
    fn sums_list_the_files_and_need_those_to_boot() {
        let h = |c: char| c.to_string().repeat(64);
        let text = format!("{}  zImage\n{}  rootfs.cpio.uboot\n{}  ./bread-sama5d3_bi40.dtb\n{} *./bread-sama5d3_br20.dtb\n{}  bread-sama5d3_qt40.dtb\n{}  ./extra.txt\n", h('a'), h('b'), h('c'), h('d'), h('f'), h('E'));
        let got = sums(&text).unwrap();
        assert_eq!(got.len(), 6);
        assert_eq!(got[0], ("zImage".to_string(), h('a')));
        assert_eq!(got[3].1, h('d'));
        assert_eq!(got[5], ("extra.txt".to_string(), h('e')));
        for f in REQUIRED {
            assert_eq!(sums(&text.replace(f, "other")).unwrap_err(), format!("{f} not in SHA256SUMS"));
        }
        assert!(sums(&text.replace(&h('b'), "abc")).is_err());
        assert!(sums(&text.replace("./extra.txt", "../etc/passwd")).is_err());
        assert!(sums(&text.replace("./extra.txt", "sub/extra.txt")).is_err());
        assert!(sums(&text.replace("./extra.txt", ".hidden")).is_err());
    }

    #[test]
    fn a_whole_image_checks_and_a_damaged_one_doesnt() {
        let dir = std::env::temp_dir().join(format!("dumbfw-image-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let mut text = String::new();
        for f in REQUIRED {
            fs::write(dir.join(f), f.as_bytes()).unwrap();
            text += &format!("{}  {f}\n", sha256(f.as_bytes()));
        }
        fs::write(dir.join("SHA256SUMS"), &text).unwrap();
        let d = dir.to_str().unwrap();
        let fed = Cell::new(0);
        assert_eq!(check(d, &|| fed.set(fed.get() + 1)).unwrap().1.len(), REQUIRED.len());
        assert_eq!(fed.get(), REQUIRED.len(), "the watchdog, for every file");
        fs::write(dir.join("zImage"), b"damaged").unwrap();
        assert_eq!(check(d, &|| {}).unwrap_err(), "zImage doesn't match SHA256SUMS");
        fs::remove_file(dir.join("zImage")).unwrap();
        assert!(check(d, &|| {}).unwrap_err().starts_with("zImage: "));
        fs::remove_file(dir.join("SHA256SUMS")).unwrap();
        assert!(check(d, &|| {}).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
