//! ISO/IEC 18004 Model 2 순수 Rust QR 인코더(버전 1..=10, ECC-L, 최대 271 UTF-8 바이트).
//! 페이로드 길이에 맞는 최소 버전을 고르고 8개 마스크 중 4규칙 패널티가 가장 낮은 마스크를 선택한다.
#![expect(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "버전 1..=10 격자 크기와 RS 블록 표 경계는 ISO/IEC 18004 고정 상수와 테스트로 검증한다"
)]

/// 지원하는 최대 QR 버전(V10)의 한 변 모듈 수.
pub const SIZE: usize = 57;
/// ISO/IEC 18004 최소 조용한 영역(양쪽 4모듈).
pub const QUIET_ZONE: usize = 4;
/// 최대 페이로드 바이트 수(V10-L Byte 모드).
pub const MAX_PAYLOAD_BYTES: usize = 271;

#[derive(Debug, Clone, Copy)]
struct VersionSpec {
    version: usize,
    ec_per_block: usize,
    g1_blocks: usize,
    g1_data: usize,
    g2_blocks: usize,
    g2_data: usize,
    align: &'static [usize],
}

impl VersionSpec {
    const fn total_data_codewords(&self) -> usize {
        self.g1_blocks * self.g1_data + self.g2_blocks * self.g2_data
    }

    const fn header_bytes(&self) -> usize {
        if self.version <= 9 { 2 } else { 3 }
    }

    const fn max_payload_bytes(&self) -> usize {
        self.total_data_codewords()
            .saturating_sub(self.header_bytes())
    }

    const fn dimension(&self) -> usize {
        17 + self.version * 4
    }
}

const SPECS_L: &[VersionSpec] = &[
    VersionSpec {
        version: 1,
        ec_per_block: 7,
        g1_blocks: 1,
        g1_data: 19,
        g2_blocks: 0,
        g2_data: 0,
        align: &[],
    },
    VersionSpec {
        version: 2,
        ec_per_block: 10,
        g1_blocks: 1,
        g1_data: 34,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 18],
    },
    VersionSpec {
        version: 3,
        ec_per_block: 15,
        g1_blocks: 1,
        g1_data: 55,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 22],
    },
    VersionSpec {
        version: 4,
        ec_per_block: 20,
        g1_blocks: 1,
        g1_data: 80,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 26],
    },
    VersionSpec {
        version: 5,
        ec_per_block: 26,
        g1_blocks: 1,
        g1_data: 108,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 30],
    },
    VersionSpec {
        version: 6,
        ec_per_block: 18,
        g1_blocks: 2,
        g1_data: 68,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 34],
    },
    VersionSpec {
        version: 7,
        ec_per_block: 20,
        g1_blocks: 2,
        g1_data: 78,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 22, 38],
    },
    VersionSpec {
        version: 8,
        ec_per_block: 24,
        g1_blocks: 2,
        g1_data: 97,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 24, 42],
    },
    VersionSpec {
        version: 9,
        ec_per_block: 30,
        g1_blocks: 2,
        g1_data: 116,
        g2_blocks: 0,
        g2_data: 0,
        align: &[6, 26, 46],
    },
    VersionSpec {
        version: 10,
        ec_per_block: 18,
        g1_blocks: 2,
        g1_data: 68,
        g2_blocks: 2,
        g2_data: 69,
        align: &[6, 28, 50],
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Qr {
    size: usize,
    cells: Vec<Vec<bool>>,
}

impl Qr {
    pub fn encode(value: &str) -> Result<Self, &'static str> {
        let payload = value.as_bytes();
        if payload.len() > MAX_PAYLOAD_BYTES {
            return Err("pairing URL exceeds QR capacity");
        }
        let spec = SPECS_L
            .iter()
            .find(|s| payload.len() <= s.max_payload_bytes())
            .ok_or("pairing URL exceeds QR capacity")?;

        let data = encode_data_codewords(payload, spec);
        let codewords = interleave_with_ec(&data, spec);

        let size = spec.dimension();
        let mut matrix = vec![vec![false; size]; size];
        let mut reserved = vec![vec![false; size]; size];
        place_function_patterns(&mut matrix, &mut reserved, spec);
        place_data_bits(&mut matrix, &reserved, size, &codewords);

        let mut best_penalty = usize::MAX;
        let mut best_matrix = matrix.clone();
        for mask in 0_u8..8 {
            let mut candidate = matrix.clone();
            apply_mask(&mut candidate, &reserved, size, mask);
            write_format_bits(&mut candidate, size, mask);
            let penalty = penalty_score(&candidate, size);
            if penalty < best_penalty {
                best_penalty = penalty;
                best_matrix = candidate;
            }
        }

        Ok(Self {
            size,
            cells: best_matrix,
        })
    }

    /// 한 변의 모듈 수(버전 1은 21, 버전 8은 49, 버전 9는 53, 버전 10은 57).
    pub fn size(&self) -> usize {
        self.size
    }

    /// 4모듈 조용한 영역을 양쪽에 더한 전체 한 변 모듈 수.
    pub fn total_modules(&self) -> usize {
        self.size + QUIET_ZONE * 2
    }

    pub fn dark(&self, x: usize, y: usize) -> bool {
        self.cells
            .get(y)
            .and_then(|r| r.get(x))
            .copied()
            .unwrap_or(false)
    }

    /// 네 칸 quiet zone을 포함한, 밝은 배경 터미널용 Unicode 반블록 QR.
    pub fn terminal(&self) -> String {
        let total = self.total_modules();
        let mut out = String::new();
        for y in (0..total).step_by(2) {
            for x in 0..total {
                let at = |yy: usize| {
                    x >= QUIET_ZONE
                        && yy >= QUIET_ZONE
                        && x - QUIET_ZONE < self.size
                        && yy - QUIET_ZONE < self.size
                        && self.dark(x - QUIET_ZONE, yy - QUIET_ZONE)
                };
                out.push(match (at(y), at(y + 1)) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    _ => ' ',
                });
            }
            out.push('\n');
        }
        out
    }

    /// 다크 터미널 반전과 BCE 번짐을 막기 위해 줄마다 순흑/순백 truecolor ANSI 코드를 감싼 출력.
    pub fn terminal_ansi(&self) -> String {
        let mut out = String::new();
        for line in self.terminal().lines() {
            out.push_str("\x1b[38;2;0;0;0;48;2;255;255;255m");
            out.push_str(line);
            out.push_str("\x1b[0m\n");
        }
        out
    }
}

fn append(bits: &mut Vec<bool>, value: u32, count: u32) {
    for shift in (0..count).rev() {
        bits.push((value >> shift) & 1 != 0);
    }
}

fn encode_data_codewords(payload: &[u8], spec: &VersionSpec) -> Vec<u8> {
    let total_data = spec.total_data_codewords();
    let mut bits = Vec::with_capacity(total_data * 8);
    append(&mut bits, 4, 4);
    let count_bits = if spec.version <= 9 { 8 } else { 16 };
    append(
        &mut bits,
        u32::try_from(payload.len()).unwrap_or(0),
        count_bits,
    );
    for &b in payload {
        append(&mut bits, u32::from(b), 8);
    }
    let capacity_bits = total_data * 8;
    let terminator = capacity_bits.saturating_sub(bits.len()).min(4);
    append(&mut bits, 0, u32::try_from(terminator).unwrap_or(0));
    while !bits.len().is_multiple_of(8) {
        bits.push(false);
    }
    let mut data: Vec<u8> = bits
        .chunks(8)
        .map(|b| b.iter().fold(0, |n, bit| (n << 1) | u8::from(*bit)))
        .collect();
    let mut pad = 0;
    while data.len() < total_data {
        data.push(if pad % 2 == 0 { 0xec } else { 0x11 });
        pad += 1;
    }
    data
}

fn multiply(mut a: u8, mut b: u8) -> u8 {
    let mut result = 0;
    for _ in 0..8 {
        if b & 1 != 0 {
            result ^= a;
        }
        let carry = a & 0x80 != 0;
        a <<= 1;
        if carry {
            a ^= 0x1d;
        }
        b >>= 1;
    }
    result
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut divisor = vec![0_u8; degree];
    divisor[degree - 1] = 1;
    let mut root = 1_u8;
    for _ in 0..degree {
        for j in 0..degree {
            divisor[j] = multiply(divisor[j], root);
            if j + 1 < degree {
                divisor[j] ^= divisor[j + 1];
            }
        }
        root = multiply(root, 2);
    }
    divisor
}

fn reed_solomon(data: &[u8], divisor: &[u8]) -> Vec<u8> {
    let mut out = vec![0_u8; divisor.len()];
    for &b in data {
        let factor = b ^ out[0];
        out.rotate_left(1);
        out[divisor.len() - 1] = 0;
        for i in 0..divisor.len() {
            out[i] ^= multiply(divisor[i], factor);
        }
    }
    out
}

fn interleave_with_ec(data: &[u8], spec: &VersionSpec) -> Vec<u8> {
    let divisor = rs_generator(spec.ec_per_block);
    let total_blocks = spec.g1_blocks + spec.g2_blocks;
    let mut blocks = Vec::with_capacity(total_blocks);
    let mut offset = 0;
    for idx in 0..total_blocks {
        let len = if idx < spec.g1_blocks {
            spec.g1_data
        } else {
            spec.g2_data
        };
        let block = data[offset..offset + len].to_vec();
        let ecc = reed_solomon(&block, &divisor);
        blocks.push((block, ecc));
        offset += len;
    }
    let max_data = spec.g1_data.max(spec.g2_data);
    let mut codewords =
        Vec::with_capacity(spec.total_data_codewords() + total_blocks * spec.ec_per_block);
    for i in 0..max_data {
        for (d, _) in &blocks {
            if let Some(&v) = d.get(i) {
                codewords.push(v);
            }
        }
    }
    for i in 0..spec.ec_per_block {
        for (_, e) in &blocks {
            codewords.push(e[i]);
        }
    }
    codewords
}

fn place_function_patterns(
    matrix: &mut [Vec<bool>],
    reserved: &mut [Vec<bool>],
    spec: &VersionSpec,
) {
    let size = spec.dimension();
    let mut mark = |x: usize, y: usize, dark: bool| {
        matrix[y][x] = dark;
        reserved[y][x] = true;
    };
    for c in 0..size {
        mark(6, c, c % 2 == 0);
        mark(c, 6, c % 2 == 0);
    }
    for (cx, cy) in [(3, 3), (size - 4, 3), (3, size - 4)] {
        for dy in -4_i32..=4 {
            for dx in -4_i32..=4 {
                let x = i32::try_from(cx).unwrap_or(0) + dx;
                let y = i32::try_from(cy).unwrap_or(0) + dy;
                if let (Ok(x), Ok(y)) = (usize::try_from(x), usize::try_from(y))
                    && x < size
                    && y < size
                {
                    let d = dx.abs().max(dy.abs());
                    mark(x, y, d != 2 && d != 4);
                }
            }
        }
    }
    if !spec.align.is_empty() {
        let last = spec.align.len() - 1;
        for (i, &x) in spec.align.iter().enumerate() {
            for (j, &y) in spec.align.iter().enumerate() {
                if (i == 0 && (j == 0 || j == last)) || (i == last && j == 0) {
                    continue;
                }
                for dy in -2_i32..=2 {
                    for dx in -2_i32..=2 {
                        let xx = usize::try_from(i32::try_from(x).unwrap_or(0) + dx).unwrap_or(0);
                        let yy = usize::try_from(i32::try_from(y).unwrap_or(0) + dy).unwrap_or(0);
                        mark(xx, yy, dx.abs().max(dy.abs()) != 1);
                    }
                }
            }
        }
    }
    // Format info placeholders + dark module
    for i in 0..=5 {
        mark(8, i, false);
    }
    mark(8, 7, false);
    mark(8, 8, false);
    mark(7, 8, false);
    for i in 9..15 {
        mark(14 - i, 8, false);
    }
    for i in 0..8 {
        mark(size - 1 - i, 8, false);
    }
    for i in 8..15 {
        mark(8, size - 15 + i, false);
    }
    mark(8, size - 8, true);

    // Version info (V >= 7)
    if spec.version >= 7 {
        let mut remainder = u32::try_from(spec.version).unwrap_or(0);
        for _ in 0..12 {
            remainder = (remainder << 1) ^ ((remainder >> 11) * 0x1f25);
        }
        let version = (u32::try_from(spec.version).unwrap_or(0) << 12) | remainder;
        for i in 0..18 {
            let dark = (version >> i) & 1 != 0;
            let a = size - 11 + i % 3;
            let b = i / 3;
            mark(a, b, dark);
            mark(b, a, dark);
        }
    }
}

fn place_data_bits(
    matrix: &mut [Vec<bool>],
    reserved: &[Vec<bool>],
    size: usize,
    codewords: &[u8],
) {
    let mut index = 0;
    let mut right = size - 1;
    let mut up = true;
    while right > 0 {
        if right == 6 {
            right -= 1;
        }
        for v in 0..size {
            let y = if up { size - 1 - v } else { v };
            for x in [right, right - 1] {
                if !reserved[y][x] {
                    let bit = codewords
                        .get(index / 8)
                        .is_some_and(|b| (b >> (7 - index % 8)) & 1 != 0);
                    matrix[y][x] = bit;
                    index += 1;
                }
            }
        }
        up = !up;
        right = right.saturating_sub(2);
    }
}

fn apply_mask(matrix: &mut [Vec<bool>], reserved: &[Vec<bool>], size: usize, mask: u8) {
    for y in 0..size {
        for x in 0..size {
            if reserved[y][x] {
                continue;
            }
            let invert = match mask {
                0 => (y + x).is_multiple_of(2),
                1 => y.is_multiple_of(2),
                2 => x.is_multiple_of(3),
                3 => (y + x).is_multiple_of(3),
                4 => (y / 2 + x / 3).is_multiple_of(2),
                5 => (y * x) % 2 + (y * x) % 3 == 0,
                6 => ((y * x) % 2 + (y * x) % 3).is_multiple_of(2),
                _ => ((y + x) % 2 + (y * x) % 3).is_multiple_of(2),
            };
            if invert {
                matrix[y][x] = !matrix[y][x];
            }
        }
    }
}

fn write_format_bits(matrix: &mut [Vec<bool>], size: usize, mask: u8) {
    // ECC Level L (01) + 3-bit mask, BCH(15,5), XOR 0x5412.
    let data = (0b01_u32 << 3) | u32::from(mask & 0x07);
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    let format = ((data << 10) | rem) ^ 0x5412;

    for (i, row) in matrix.iter_mut().enumerate().take(6) {
        row[8] = (format >> i) & 1 != 0;
    }
    matrix[7][8] = (format >> 6) & 1 != 0;
    matrix[8][8] = (format >> 7) & 1 != 0;
    matrix[8][7] = (format >> 8) & 1 != 0;
    for i in 9..15 {
        matrix[8][14 - i] = (format >> i) & 1 != 0;
    }
    for i in 0..8 {
        matrix[8][size - 1 - i] = (format >> i) & 1 != 0;
    }
    for i in 8..15 {
        matrix[size - 15 + i][8] = (format >> i) & 1 != 0;
    }
    matrix[size - 8][8] = true;
}

/// ISO/IEC 18004 4규칙 패널티 점수(연속 모듈, 2x2 블록, 가짜 파인더 패턴, 흑백 비율).
fn penalty_score(matrix: &[Vec<bool>], size: usize) -> usize {
    const FINDER_A: [bool; 11] = [
        true, false, true, true, true, false, true, false, false, false, false,
    ];
    const FINDER_B: [bool; 11] = [
        false, false, false, false, true, false, true, true, true, false, true,
    ];
    let mut penalty = 0_usize;

    // Rule 1 & Rule 3 on rows
    for row in matrix.iter().take(size) {
        let mut run_color = row[0];
        let mut run_len = 1_usize;
        for &cell in row.iter().take(size).skip(1) {
            if cell == run_color {
                run_len += 1;
                if run_len == 5 {
                    penalty += 3;
                } else if run_len > 5 {
                    penalty += 1;
                }
            } else {
                run_color = cell;
                run_len = 1;
            }
        }
        if size >= 11 {
            for x in 0..=size - 11 {
                let slice = &row[x..x + 11];
                if slice == FINDER_A || slice == FINDER_B {
                    penalty += 40;
                }
            }
        }
    }

    // Rule 1 & Rule 3 on columns
    for x in 0..size {
        let mut run_color = matrix[0][x];
        let mut run_len = 1_usize;
        for row in matrix.iter().take(size).skip(1) {
            if row[x] == run_color {
                run_len += 1;
                if run_len == 5 {
                    penalty += 3;
                } else if run_len > 5 {
                    penalty += 1;
                }
            } else {
                run_color = row[x];
                run_len = 1;
            }
        }
        if size >= 11 {
            for y in 0..=size - 11 {
                let match_a = (0..11).all(|k| matrix[y + k][x] == FINDER_A[k]);
                let match_b = (0..11).all(|k| matrix[y + k][x] == FINDER_B[k]);
                if match_a || match_b {
                    penalty += 40;
                }
            }
        }
    }

    // Rule 2: 2x2 same-color blocks
    for y in 0..size - 1 {
        for x in 0..size - 1 {
            let c = matrix[y][x];
            if matrix[y][x + 1] == c && matrix[y + 1][x] == c && matrix[y + 1][x + 1] == c {
                penalty += 3;
            }
        }
    }

    // Rule 4: balance of dark modules vs 50%
    let dark_count: usize = matrix
        .iter()
        .map(|row| row.iter().filter(|&&b| b).count())
        .sum();
    let total = size * size;
    let percent = (dark_count * 100) / total;
    let prev = (percent / 5) * 5;
    let next = prev + 5;
    let diff = prev.abs_diff(50).min(next.abs_diff(50));
    penalty += (diff / 5) * 10;

    penalty
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variable_version_selection_keeps_tunnel_and_tailscale_qr_compact() {
        let short = Qr::encode("https://example.test/?pair=fixture#key=fixture").unwrap();
        assert_eq!(short.size(), 29, "46B fits Version 3 (29x29)");

        // Typical compact Tunnel URL (179 bytes) fits Version 8 (49x49) instead of V10 (57x57).
        let tunnel_url = format!(
            "https://krill-mobile.pages.dev/m/0123456789abcdef/#p={}&key={}&r={}",
            "A".repeat(43),
            "B".repeat(43),
            "c".repeat(32)
        );
        assert_eq!(tunnel_url.len(), 179);
        let tunnel_qr = Qr::encode(&tunnel_url).unwrap();
        assert_eq!(tunnel_qr.size(), 49, "179B Tunnel URL must fit Version 8");

        // Typical Tailscale URL (~217 bytes) fits Version 9 (53x53).
        let ts_url = format!(
            "https://krill-mobile.pages.dev/m/0123456789abcdef/#p={}&key={}&r={}&d=macstudio.tail187d9d.ts.net:18449",
            "A".repeat(43),
            "B".repeat(43),
            "c".repeat(32)
        );
        assert!(ts_url.len() <= 230);
        let ts_qr = Qr::encode(&ts_url).unwrap();
        assert_eq!(ts_qr.size(), 53, "217B Tailscale URL must fit Version 9");

        // Max-capacity 271B payload uses Version 10 (57x57).
        let max_qr = Qr::encode(&"a".repeat(271)).unwrap();
        assert_eq!(max_qr.size(), SIZE);
        assert!(Qr::encode(&"a".repeat(272)).is_err());
    }

    #[test]
    fn qr_capacity_quiet_zone_and_finder_patterns() {
        for text in [
            "https://example.test/?pair=fixture#key=fixture".to_owned(),
            "a".repeat(179),
            "a".repeat(217),
            "a".repeat(271),
        ] {
            let q = Qr::encode(&text).unwrap();
            let s = q.size();
            assert!(q.dark(0, 0));
            assert!(!q.dark(1, 1));
            assert!(q.dark(3, 3));
            assert!(q.dark(s - 1, 0));
            assert!(q.dark(0, s - 1));
            assert!(q.dark(8, s - 8), "dark module must be set");
            // Two format copies must agree.
            for i in 0..6 {
                assert_eq!(q.dark(8, i), q.dark(s - 1 - i, 8));
            }
            assert_eq!(q.dark(8, 7), q.dark(s - 7, 8));
            assert_eq!(q.dark(8, 8), q.dark(s - 8, 8));
            assert_eq!(q.dark(7, 8), q.dark(8, s - 7));
            for i in 9..15 {
                assert_eq!(q.dark(14 - i, 8), q.dark(8, s - 15 + i));
            }
            let expected_lines = q.total_modules().div_ceil(2);
            assert_eq!(q.terminal().lines().count(), expected_lines);
            let ansi = q.terminal_ansi();
            assert_eq!(ansi.lines().count(), expected_lines);
            assert!(
                ansi.lines()
                    .all(|line| line.starts_with("\x1b[38;2;0;0;0;48;2;255;255;255m")
                        && line.ends_with("\x1b[0m"))
            );
        }
    }

    #[test]
    fn optimal_mask_beats_fixed_mask_zero_on_realistic_url() {
        let url = format!(
            "https://krill-mobile.pages.dev/m/70d20a8c6424b838/#p={}&key={}&r={}",
            "0123456789abcdef0123456789abcdef0123456789a",
            "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopq",
            "0123456789abcdef0123456789abcdef"
        );
        let q = Qr::encode(&url).unwrap();
        let chosen = penalty_score(&q.cells, q.size());
        // Compare against forcing mask 0 on the same version.
        let spec = SPECS_L
            .iter()
            .find(|s| url.len() <= s.max_payload_bytes())
            .unwrap();
        let data = encode_data_codewords(url.as_bytes(), spec);
        let cw = interleave_with_ec(&data, spec);
        let size = spec.dimension();
        let mut m0 = vec![vec![false; size]; size];
        let mut res = vec![vec![false; size]; size];
        place_function_patterns(&mut m0, &mut res, spec);
        place_data_bits(&mut m0, &res, size, &cw);
        apply_mask(&mut m0, &res, size, 0);
        write_format_bits(&mut m0, size, 0);
        let mask0_penalty = penalty_score(&m0, size);
        assert!(
            chosen <= mask0_penalty,
            "chosen penalty {chosen} must beat or tie mask 0 penalty {mask0_penalty}"
        );
    }
}
