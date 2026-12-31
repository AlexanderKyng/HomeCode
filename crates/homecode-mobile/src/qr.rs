//! Minimal QR Code encoder (byte mode, error correction level L) used by the
//! desktop pairing UI. Based on the public ISO/IEC 18004 algorithm and the
//! well-known Nayuki reference structure.

#[derive(Debug, Clone)]
pub struct QrCode {
    size: usize,
    modules: Vec<bool>,
}

impl QrCode {
    pub fn size(&self) -> usize {
        self.size
    }

    pub fn dark(&self, x: usize, y: usize) -> bool {
        x < self.size && y < self.size && self.modules[y * self.size + x]
    }

    pub fn encode_text(text: &str) -> Result<Self, String> {
        let data = text.as_bytes();
        let mut version = 1usize;
        loop {
            if version > 14 {
                return Err("pairing URI is too large for the QR encoder".to_string());
            }
            let cap = data_codewords(version)?;
            let count_bits = if version <= 9 { 8 } else { 16 };
            let needed_bits = 4 + count_bits + data.len() * 8;
            if needed_bits <= cap * 8 {
                break;
            }
            version += 1;
        }
        let count_bits = if version <= 9 { 8 } else { 16 };
        if version <= 9 && data.len() > 255 {
            return Err("data too large for 8-bit QR length field".to_string());
        }
        let cap = data_codewords(version)?;
        let ecc_per_block = ecc_per_block(version);
        let blocks = num_blocks(version);
        let mut bits = Vec::new();
        push_bits(&mut bits, 0b0100, 4);
        push_bits(&mut bits, data.len() as u32, count_bits);
        for &b in data {
            push_bits(&mut bits, b as u32, 8);
        }
        // Terminator + byte alignment.
        let max_bits = cap * 8;
        let term = (max_bits.saturating_sub(bits.len())).min(4);
        push_bits(&mut bits, 0, term);
        while bits.len() % 8 != 0 {
            bits.push(false);
        }
        let mut data_bytes = Vec::with_capacity(cap);
        for chunk in bits.chunks(8) {
            let mut v = 0u8;
            for &bit in chunk {
                v = (v << 1) | u8::from(bit);
            }
            data_bytes.push(v);
        }
        let mut pad = 0xECu8;
        while data_bytes.len() < cap {
            data_bytes.push(pad);
            pad = if pad == 0xEC { 0x11 } else { 0xEC };
        }
        // Split into blocks (first blocks are shorter when uneven).
        let base_len = cap / blocks;
        let remainder = cap % blocks;
        let mut blocks_data: Vec<Vec<u8>> = Vec::with_capacity(blocks);
        let mut offset = 0usize;
        for i in 0..blocks {
            let len = base_len + usize::from(i >= blocks - remainder);
            blocks_data.push(data_bytes[offset..offset + len].to_vec());
            offset += len;
        }
        let ecc_blocks: Vec<Vec<u8>> = blocks_data
            .iter()
            .map(|block| reed_solomon(block, ecc_per_block))
            .collect();
        let mut codewords = Vec::with_capacity(cap + ecc_per_block * blocks);
        let max_data = blocks_data.iter().map(Vec::len).max().unwrap_or(0);
        for i in 0..max_data {
            for block in &blocks_data {
                if let Some(&b) = block.get(i) {
                    codewords.push(b);
                }
            }
        }
        for i in 0..ecc_per_block {
            for block in &ecc_blocks {
                if let Some(&b) = block.get(i) {
                    codewords.push(b);
                }
            }
        }

        let size = 17 + 4 * version;
        let mut base = vec![false; size * size];
        let mut function = vec![false; size * size];
        let set =
            |x: isize, y: isize, dark: bool, modules: &mut Vec<bool>, function: &mut Vec<bool>| {
                if x >= 0 && y >= 0 && (x as usize) < size && (y as usize) < size {
                    let idx = y as usize * size + x as usize;
                    modules[idx] = dark;
                    function[idx] = true;
                }
            };
        // Finder patterns + separators.
        for &(cx, cy) in &[
            (3isize, 3isize),
            (size as isize - 4, 3),
            (3, size as isize - 4),
        ] {
            for dy in -4isize..=4 {
                for dx in -4isize..=4 {
                    let dist = dx.abs().max(dy.abs());
                    let dark = dist != 2 && dist != 4;
                    set(cx + dx, cy + dy, dark, &mut base, &mut function);
                }
            }
        }
        // Timing patterns (between the finder separators).
        for i in 8..size.saturating_sub(8) {
            let dark = i % 2 == 0;
            set(6, i as isize, dark, &mut base, &mut function);
            set(i as isize, 6, dark, &mut base, &mut function);
        }
        // Alignment patterns.
        let positions = alignment_positions(version, size);
        for (i, &ay) in positions.iter().enumerate() {
            for (j, &ax) in positions.iter().enumerate() {
                let last = positions.len() - 1;
                if i == 0 && (j == 0 || j == last) || i == last && j == 0 {
                    continue;
                }
                for dy in -2isize..=2 {
                    for dx in -2isize..=2 {
                        let dist = dx.abs().max(dy.abs());
                        set(
                            ax as isize + dx,
                            ay as isize + dy,
                            dist != 1,
                            &mut base,
                            &mut function,
                        );
                    }
                }
            }
        }
        // Reserve format areas and dark module.
        for i in 0..9isize {
            if i == 6 {
                continue;
            }
            set(8, i, false, &mut base, &mut function);
            set(i, 8, false, &mut base, &mut function);
        }
        for i in 0..8 {
            set(
                size as isize - 1 - i as isize,
                8,
                false,
                &mut base,
                &mut function,
            );
            set(
                8,
                size as isize - 1 - i as isize,
                false,
                &mut base,
                &mut function,
            );
        }
        set(8, size as isize - 8, true, &mut base, &mut function);
        // Version information for v7+.
        if version >= 7 {
            let mut rem = version as u32;
            for _ in 0..12 {
                rem = (rem << 1) ^ ((rem >> 11) * 0x1F25);
            }
            let bits = ((version as u32) << 12) | rem;
            for i in 0..18 {
                let dark = ((bits >> i) & 1) != 0;
                let a = size as isize - 11 + (i % 3) as isize;
                let b = (i / 3) as isize;
                set(a, b, dark, &mut base, &mut function);
                set(b, a, dark, &mut base, &mut function);
            }
        }
        // Place data bits.
        let mut i_bit = 0usize;
        let total_bits = codewords.len() * 8;
        let mut right = size as isize - 1;
        while right >= 1 {
            if right == 6 {
                right = 5;
            }
            for vert in 0..size {
                for j in 0..2 {
                    let x = (right - j) as usize;
                    let upward = ((right + 1) & 2) == 0;
                    let y = if upward { size - 1 - vert } else { vert };
                    let idx = y * size + x;
                    if !function[idx] && i_bit < total_bits {
                        let byte = codewords[i_bit / 8];
                        let bit = ((byte >> (7 - (i_bit % 8))) & 1) != 0;
                        base[idx] = bit;
                        i_bit += 1;
                    }
                }
            }
            right -= 2;
        }
        // Choose best mask.
        let mut best: Option<(i32, Vec<bool>)> = None;
        for mask in 0..8u8 {
            let mut candidate = base.clone();
            for y in 0..size {
                for x in 0..size {
                    let idx = y * size + x;
                    if !function[idx] && mask_bit(mask, x, y) {
                        candidate[idx] = !candidate[idx];
                    }
                }
            }
            draw_format(&mut candidate, size, mask);
            let penalty = penalty(&candidate, size);
            if best.as_ref().is_none_or(|(p, _)| penalty < *p) {
                best = Some((penalty, candidate));
            }
        }
        let modules = best.map(|(_, m)| m).unwrap_or(base);
        Ok(Self { size, modules })
    }
}

fn draw_format(modules: &mut [bool], size: usize, mask: u8) {
    // ECC level L has format value 01.
    let data = (0b01u32 << 3) | mask as u32;
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    let bits = ((data << 10) | rem) ^ 0x5412;
    let mut set = |x: isize, y: isize, dark: bool| {
        if x >= 0 && y >= 0 && (x as usize) < size && (y as usize) < size {
            modules[y as usize * size + x as usize] = dark;
        }
    };
    for i in 0..=5 {
        set(8, i, ((bits >> i) & 1) != 0);
    }
    set(8, 7, ((bits >> 6) & 1) != 0);
    set(8, 8, ((bits >> 7) & 1) != 0);
    set(7, 8, ((bits >> 8) & 1) != 0);
    for i in 9..15 {
        set(14 - i, 8, ((bits >> i) & 1) != 0);
    }
    for i in 0..8 {
        set(size as isize - 1 - i, 8, ((bits >> i) & 1) != 0);
    }
    for i in 8..15 {
        set(8, size as isize - 15 + i, ((bits >> i) & 1) != 0);
    }
    set(8, size as isize - 8, true);
}

fn mask_bit(mask: u8, x: usize, y: usize) -> bool {
    let (x, y) = (x as i32, y as i32);
    match mask {
        0 => (x + y) % 2 == 0,
        1 => y % 2 == 0,
        2 => x % 3 == 0,
        3 => (x + y) % 3 == 0,
        4 => (x / 3 + y / 2) % 2 == 0,
        5 => (x * y) % 2 + (x * y) % 3 == 0,
        6 => ((x * y) % 2 + (x * y) % 3) % 2 == 0,
        7 => ((x + y) % 2 + (x * y) % 3) % 2 == 0,
        _ => false,
    }
}

fn penalty(modules: &[bool], size: usize) -> i32 {
    let mut score = 0i32;
    let at = |x: usize, y: usize| modules[y * size + x];
    // Runs in rows and columns.
    for y in 0..size {
        let mut run_color = at(0, y);
        let mut run_len = 1usize;
        for x in 1..size {
            if at(x, y) == run_color {
                run_len += 1;
            } else {
                if run_len >= 5 {
                    score += 3 + (run_len as i32 - 5);
                }
                run_color = at(x, y);
                run_len = 1;
            }
        }
        if run_len >= 5 {
            score += 3 + (run_len as i32 - 5);
        }
    }
    for x in 0..size {
        let mut run_color = at(x, 0);
        let mut run_len = 1usize;
        for y in 1..size {
            if at(x, y) == run_color {
                run_len += 1;
            } else {
                if run_len >= 5 {
                    score += 3 + (run_len as i32 - 5);
                }
                run_color = at(x, y);
                run_len = 1;
            }
        }
        if run_len >= 5 {
            score += 3 + (run_len as i32 - 5);
        }
    }
    // 2x2 same-color blocks.
    for y in 0..size - 1 {
        for x in 0..size - 1 {
            let c = at(x, y);
            if at(x + 1, y) == c && at(x, y + 1) == c && at(x + 1, y + 1) == c {
                score += 3;
            }
        }
    }
    // Finder-like pattern 1:1:3:1:1 with four white modules on either side.
    let pattern_a = [
        true, false, true, true, true, false, true, false, false, false, false,
    ];
    let pattern_b = [
        false, false, false, false, true, false, true, true, true, false, true,
    ];
    for y in 0..size {
        for x in 0..size.saturating_sub(10) {
            let matches_a = (0..11).all(|k| at(x + k, y) == pattern_a[k]);
            let matches_b = (0..11).all(|k| at(x + k, y) == pattern_b[k]);
            if matches_a || matches_b {
                score += 40;
            }
        }
    }
    for x in 0..size {
        for y in 0..size.saturating_sub(10) {
            let matches_a = (0..11).all(|k| at(x, y + k) == pattern_a[k]);
            let matches_b = (0..11).all(|k| at(x, y + k) == pattern_b[k]);
            if matches_a || matches_b {
                score += 40;
            }
        }
    }
    let dark = modules.iter().filter(|&&b| b).count() as i32;
    let total = (size * size) as i32;
    let k = ((dark * 20 - total * 10).abs() / total) * 10;
    score += k;
    score
}

fn alignment_positions(version: usize, size: usize) -> Vec<usize> {
    let table: &[usize] = match version {
        1 => &[],
        2 => &[6, 18],
        3 => &[6, 22],
        4 => &[6, 26],
        5 => &[6, 30],
        6 => &[6, 34],
        7 => &[6, 22, 38],
        8 => &[6, 24, 42],
        9 => &[6, 26, 46],
        10 => &[6, 28, 50],
        11 => &[6, 30, 54],
        12 => &[6, 32, 58],
        13 => &[6, 34, 62],
        14 => &[6, 26, 46, 66],
        _ => &[],
    };
    let _ = size;
    table.to_vec()
}

fn num_raw_data_modules(version: usize) -> usize {
    let mut result = (16 * version + 128) * version + 64;
    if version >= 2 {
        let num_align = version / 7 + 2;
        result -= (25 * num_align - 10) * num_align - 55;
        if version >= 7 {
            result -= 36;
        }
    }
    result
}

fn data_codewords(version: usize) -> Result<usize, String> {
    let total = num_raw_data_modules(version) / 8;
    let ecc = ecc_per_block(version);
    let blocks = num_blocks(version);
    let data = total
        .checked_sub(ecc * blocks)
        .ok_or_else(|| "invalid QR version".to_string())?;
    Ok(data)
}

fn ecc_per_block(version: usize) -> usize {
    const TABLE: [usize; 15] = [0, 7, 10, 15, 20, 26, 18, 20, 24, 30, 18, 20, 24, 26, 30];
    TABLE.get(version).copied().unwrap_or(30)
}

fn num_blocks(version: usize) -> usize {
    const TABLE: [usize; 15] = [0, 1, 1, 1, 1, 1, 2, 2, 2, 2, 4, 4, 4, 4, 4];
    TABLE.get(version).copied().unwrap_or(4)
}

fn push_bits(out: &mut Vec<bool>, value: u32, len: usize) {
    for i in (0..len).rev() {
        out.push(((value >> i) & 1) != 0);
    }
}

fn gf_mul(x: u8, y: u8) -> u8 {
    let mut z = 0u8;
    for i in (0..8).rev() {
        z = (z << 1) ^ ((z >> 7) * 0x1D);
        if ((y >> i) & 1) != 0 {
            z ^= x;
        }
    }
    z
}

fn reed_solomon(data: &[u8], degree: usize) -> Vec<u8> {
    // Generator polynomial coefficients (monic, highest degree first).
    let mut generator = vec![0u8; degree];
    generator[degree - 1] = 1;
    let mut root = 1u8;
    for _ in 0..degree {
        for j in 0..degree {
            generator[j] = gf_mul(generator[j], root);
            if j + 1 < degree {
                generator[j] ^= generator[j + 1];
            }
        }
        root = gf_mul(root, 0x02);
    }
    let mut result = vec![0u8; degree];
    for &b in data {
        let factor = b ^ result[0];
        result.copy_within(1.., 0);
        result[degree - 1] = 0;
        for i in 0..degree {
            result[i] ^= gf_mul(generator[i], factor);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_small_text() {
        let qr = QrCode::encode_text("hello").unwrap();
        assert_eq!(qr.size(), 21);
        assert!(qr.dark(0, 0));
    }
}
