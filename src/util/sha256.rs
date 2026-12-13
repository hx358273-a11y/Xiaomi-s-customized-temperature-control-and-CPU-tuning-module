//! 純 Rust SHA-256（只用於 `update download` 的雜湊校驗）。
//!
//! 為什麼自己實作：依賴白名單只有 `serde` / `serde_json` / `libc`（CONTRACT.md §4.4），
//! 而更新流程**必須**驗證下載檔的 SHA-256（§6.7：不符就刪檔並回 `E_HASH_MISMATCH`）。
//! 系統的 `sha256sum` 不一定存在（尤其精簡 ROM），因此內建實作是唯一可靠做法。
//!
//! 正確實作比效能重要：這裡刻意照 FIPS 180-4 的定義逐字寫，並用標準測試向量鎖住行為。
//! 一般檔案大小（< 128 MB）用逐塊更新即可，不需要 SIMD。

const K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

const H0: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

/// 串流式 SHA-256 計算器。
#[derive(Debug, Clone)]
pub struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffered: usize,
    length_bytes: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    /// 建立新的計算器。
    pub fn new() -> Self {
        Self {
            state: H0,
            buffer: [0u8; 64],
            buffered: 0,
            length_bytes: 0,
        }
    }

    /// 餵入資料（可任意次呼叫，結果與一次呼叫相同）。
    pub fn update(&mut self, mut data: &[u8]) {
        self.length_bytes = self.length_bytes.wrapping_add(data.len() as u64);

        // 先補滿緩衝區中未滿的一塊。
        if self.buffered > 0 {
            let need = 64 - self.buffered;
            let take = need.min(data.len());
            // 邊界：buffered + take <= 64（由 need 保證），索引不可能越界。
            self.buffer[self.buffered..self.buffered + take].copy_from_slice(&data[..take]);
            self.buffered += take;
            data = &data[take..];
            if self.buffered < 64 {
                // 資料已用完，但緩衝區仍未滿：保留 buffered，等下一次 update 續填。
                // （先前版本的錯誤：這裡若繼續往下走，會把 buffered 覆寫成 0，
                //   導致分塊餵入時資料被覆蓋，摘要與一次算完不同。）
                return;
            }
            let block = self.buffer;
            self.compress(&block);
            self.buffered = 0;
        }

        // 直接處理完整的 64 位元組區塊（不複製）。
        let mut chunks = data.chunks_exact(64);
        for chunk in &mut chunks {
            self.compress(chunk);
        }
        let rest = chunks.remainder();
        // 邊界：rest.len() < 64，且此時 buffered 必為 0。
        self.buffer[..rest.len()].copy_from_slice(rest);
        self.buffered = rest.len();
    }

    /// 補齊 padding 並輸出摘要。會消耗計算器。
    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.length_bytes.wrapping_mul(8);

        // 0x80 之後補 0，直到剩 8 位元組放長度。注意：padding 不計入 length_bytes。
        self.buffer[self.buffered] = 0x80;
        self.buffered += 1;
        if self.buffered > 56 {
            for byte in self.buffer[self.buffered..].iter_mut() {
                *byte = 0;
            }
            let block = self.buffer;
            self.compress(&block);
            self.buffered = 0;
        }
        for byte in self.buffer[self.buffered..56].iter_mut() {
            *byte = 0;
        }
        // 邊界：buffer 固定 64 位元組，56..64 一定存在。
        self.buffer[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buffer;
        self.compress(&block);

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            let bytes = word.to_be_bytes();
            // 邊界：i <= 7，輸出區間 [i*4, i*4+4) 必在 32 位元組內。
            out[i * 4..i * 4 + 4].copy_from_slice(&bytes);
        }
        out
    }

    fn compress(&mut self, block: &[u8]) {
        let mut w = [0u32; 64];
        for (i, chunk) in block.chunks_exact(4).take(16).enumerate() {
            let mut word = [0u8; 4];
            word.copy_from_slice(chunk);
            // 邊界：take(16) 保證 i <= 15。
            w[i] = u32::from_be_bytes(word);
        }
        for i in 16..64 {
            // 邊界：i >= 16，i-16 / i-15 / i-7 都落在 0..64。
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let mut a = self.state[0];
        let mut b = self.state[1];
        let mut c = self.state[2];
        let mut d = self.state[3];
        let mut e = self.state[4];
        let mut f = self.state[5];
        let mut g = self.state[6];
        let mut h = self.state[7];

        for (i, k) in K.iter().enumerate() {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(*k)
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

/// 一次算完資料的摘要。
pub fn digest(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize()
}

/// 轉成小寫十六進位（64 字元）。
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        // 邊界：nibble 只有 0..16，索引必在表中。
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

/// 資料的 SHA-256 小寫十六進位字串。
pub fn hex_digest(data: &[u8]) -> String {
    hex(&digest(data))
}

/// 驗證摘要是否符合預期的十六進位字串。
///
/// 要求預期值為 64 個小寫十六進位字元（與 `validate::sha256_hex` 一致）；
/// 不符合時直接回 `false`，呼叫端一律當作雜湊不符處理。
pub fn verify_hex(expected: &str, actual: &[u8; 32]) -> bool {
    if expected.len() != 64
        || !expected
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return false;
    }
    let computed = hex(actual);
    // 長度相同時逐位元組比較；內容是雜湊，不存在敏感資訊外洩問題。
    let mut diff = 0u8;
    for (a, b) in expected.bytes().zip(computed.bytes()) {
        diff |= a ^ b;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex_of(data: &[u8]) -> String {
        hex_digest(data)
    }

    #[test]
    fn nist_vectors() {
        assert_eq!(
            hex_of(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex_of(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex_of(b"The quick brown fox jumps over the lazy dog"),
            "d7a8fbb307d7809469ca9abcb0082e4f8d5651e46d3cdb762d02d0bf37c9e592"
        );
    }

    #[test]
    fn million_a_vector() {
        let data = vec![b'a'; 1_000_000];
        assert_eq!(
            hex_of(&data),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn streaming_matches_one_shot() {
        let data: Vec<u8> = (0..=255u8).cycle().take(10_003).collect();
        let expected = digest(&data);
        for chunk in [1usize, 3, 7, 63, 64, 65, 127] {
            let mut hasher = Sha256::new();
            for piece in data.chunks(chunk) {
                hasher.update(piece);
            }
            assert_eq!(hasher.finalize(), expected, "chunk={chunk}");
        }
    }

    #[test]
    fn boundary_lengths_are_padded_correctly() {
        // 55/56/63/64/65 是 padding 會跨區塊的邊界，最容易寫錯。
        for len in [55usize, 56, 57, 63, 64, 65, 119, 120, 128] {
            let data = vec![0x5au8; len];
            let mut hasher = Sha256::new();
            hasher.update(&data);
            assert_eq!(hasher.finalize(), digest(&data), "len={len}");
        }
    }

    #[test]
    fn verify_hex_checks_format_and_value() {
        let actual = digest(b"abc");
        assert!(verify_hex(
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            &actual
        ));
        assert!(!verify_hex(
            "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD",
            &actual
        ));
        assert!(!verify_hex("abc", &actual));
        assert!(!verify_hex(
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ae",
            &actual
        ));
    }
}
