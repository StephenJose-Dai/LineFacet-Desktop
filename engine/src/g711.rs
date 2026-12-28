//! G.711 companding — the canonical ITU-T/Sun reference (16-bit linear PCM shifted to 13-bit for A-law
//! and 14-bit for µ-law, CLIP 8159). A-law (PCMA, payload 8) is offered first; µ-law is payload 0.
//! Pure functions, unit-tested against the standard silence codes (A-law 0xD5, µ-law 0xFF).

const BIAS: i32 = 0x84;
const CLIP: i32 = 8159;
const SEG_AEND: [i32; 8] = [0x1F, 0x3F, 0x7F, 0xFF, 0x1FF, 0x3FF, 0x7FF, 0xFFF];
const SEG_UEND: [i32; 8] = [0x3F, 0x7F, 0xFF, 0x1FF, 0x3FF, 0x7FF, 0xFFF, 0x1FFF];

fn search(val: i32, table: &[i32; 8]) -> i32 {
    for (i, &t) in table.iter().enumerate() {
        if val <= t {
            return i as i32;
        }
    }
    8
}

pub fn linear_to_alaw(pcm: i16) -> u8 {
    let mut val = (pcm as i32) >> 3; // 16-bit -> 13-bit
    let mask;
    if val >= 0 {
        mask = 0xD5;
    } else {
        mask = 0x55;
        val = -val - 1;
    }
    let seg = search(val, &SEG_AEND);
    if seg >= 8 {
        return (0x7F ^ mask) as u8;
    }
    let mut aval = seg << 4;
    aval |= if seg < 2 {
        (val >> 1) & 0x0F
    } else {
        (val >> seg) & 0x0F
    };
    (aval ^ mask) as u8
}

pub fn alaw_to_linear(a: u8) -> i16 {
    let a = (a ^ 0x55) as i32;
    let mut t = (a & 0x0F) << 4;
    let seg = (a & 0x70) >> 4;
    match seg {
        0 => t += 8,
        1 => t += 0x108,
        _ => {
            t += 0x108;
            t <<= seg - 1;
        }
    }
    if a & 0x80 != 0 {
        t as i16
    } else {
        (-t) as i16
    }
}

pub fn linear_to_ulaw(pcm: i16) -> u8 {
    let mut val = (pcm as i32) >> 2; // 16-bit -> 14-bit
    let mask;
    if val < 0 {
        val = -val;
        mask = 0x7F;
    } else {
        mask = 0xFF;
    }
    if val > CLIP {
        val = CLIP;
    }
    val += BIAS >> 2;
    let seg = search(val, &SEG_UEND);
    if seg >= 8 {
        return (0x7F ^ mask) as u8;
    }
    let uval = (seg << 4) | ((val >> (seg + 1)) & 0x0F);
    (uval ^ mask) as u8
}

pub fn ulaw_to_linear(u: u8) -> i16 {
    let u = (!u) as i32;
    let mut t = ((u & 0x0F) << 3) + BIAS;
    t <<= (u & 0x70) >> 4;
    if u & 0x80 != 0 {
        (BIAS - t) as i16
    } else {
        (t - BIAS) as i16
    }
}

/// Encode PCM to G.711 (8 = A-law, 0 = µ-law).
pub fn encode(pcm: &[i16], payload_type: u8) -> Vec<u8> {
    let f = if payload_type == 0 {
        linear_to_ulaw
    } else {
        linear_to_alaw
    };
    pcm.iter().map(|&s| f(s)).collect()
}

/// Decode G.711 to PCM (8 = A-law, 0 = µ-law).
pub fn decode(data: &[u8], payload_type: u8) -> Vec<i16> {
    let f = if payload_type == 0 {
        ulaw_to_linear
    } else {
        alaw_to_linear
    };
    data.iter().map(|&b| f(b)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_silence_codes() {
        assert_eq!(linear_to_alaw(0), 0xD5);
        assert_eq!(linear_to_ulaw(0), 0xFF);
    }

    #[test]
    fn roundtrip_is_close() {
        // Companding is lossy but the decoded value stays within a segment step of the original.
        for v in (-32000..32000).step_by(31) {
            let a = alaw_to_linear(linear_to_alaw(v as i16)) as i32;
            let u = ulaw_to_linear(linear_to_ulaw(v as i16)) as i32;
            assert!((a - v).abs() <= v.abs() / 16 + 260, "alaw {v}->{a}");
            assert!((u - v).abs() <= v.abs() / 16 + 260, "ulaw {v}->{u}");
        }
    }

    #[test]
    fn block_encode_decode() {
        let pcm: Vec<i16> = (0..160).map(|i| ((i * 200) as i16) - 16000).collect();
        assert_eq!(encode(&pcm, 8).len(), 160);
        assert_eq!(decode(&encode(&pcm, 0), 0).len(), 160);
    }
}
