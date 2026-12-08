//! Model keys, exactly as the game and Kerosene compute them.
//!
//! A model name becomes a 64-bit key: the low half of MurmurHash3_x64_128 of
//! the lower-case name, seed 0. Checked in Kerosene against all 327 keys of the
//! game's vehicle table and against `player_story000_00` = `0x6B13B6B43F959856`,
//! so the same function here gives the same keys for peds.

use std::io;

fn fmix64(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    k ^= k >> 33;
    k
}

fn rotl64(x: u64, r: u32) -> u64 {
    x.rotate_left(r)
}

/// The 64-bit model key of `name` (`0x…` hex is taken as the key itself).
pub fn key(name: &str) -> u64 {
    let name = name.trim();
    if let Some(hex) = name.strip_prefix("0x").or_else(|| name.strip_prefix("0X")) {
        if let Ok(k) = u64::from_str_radix(hex, 16) {
            return k;
        }
    }
    let name = name.to_ascii_lowercase();
    let data = name.as_bytes();
    let len = data.len();
    let nblocks = len / 16;
    let (c1, c2) = (0x87c3_7b91_1142_53d5u64, 0x4cf5_ad43_2745_937fu64);
    let (mut h1, mut h2) = (0u64, 0u64);
    for i in 0..nblocks {
        let mut k1 = u64::from_le_bytes(data[i * 16..i * 16 + 8].try_into().unwrap());
        let mut k2 = u64::from_le_bytes(data[i * 16 + 8..i * 16 + 16].try_into().unwrap());
        k1 = k1.wrapping_mul(c1);
        k1 = rotl64(k1, 31).wrapping_mul(c2);
        h1 ^= k1;
        h1 = rotl64(h1, 27).wrapping_add(h2).wrapping_mul(5).wrapping_add(0x52dc_e729);
        k2 = k2.wrapping_mul(c2);
        k2 = rotl64(k2, 33).wrapping_mul(c1);
        h2 ^= k2;
        h2 = rotl64(h2, 31).wrapping_add(h1).wrapping_mul(5).wrapping_add(0x3849_5ab5);
    }

    let tail = &data[nblocks * 16..];
    let mut k1 = 0u64;
    let mut k2 = 0u64;
    // The tail is little-endian per byte, highest byte first in the switch.
    for (i, b) in tail.iter().enumerate() {
        if i < 8 {
            k1 ^= (*b as u64) << (8 * i);
        } else {
            k2 ^= (*b as u64) << (8 * (i - 8));
        }
    }
    if !tail.is_empty() {
        if tail.len() > 8 {
            k2 = k2.wrapping_mul(c2);
            k2 = rotl64(k2, 33).wrapping_mul(c1);
            h2 ^= k2;
        }
        if !tail.is_empty() {
            k1 = k1.wrapping_mul(c1);
            k1 = rotl64(k1, 31).wrapping_mul(c2);
            h1 ^= k1;
        }
    }

    h1 ^= len as u64;
    h2 ^= len as u64;
    h1 = h1.wrapping_add(h2);
    h2 = h2.wrapping_add(h1);
    h1 = fmix64(h1);
    h2 = fmix64(h2);
    h1 = h1.wrapping_add(h2);
    h1
}

/// `key` as the game and ViceHook write it: 16 upper-case hex digits.
pub fn hex(k: u64) -> String {
    format!("{k:016X}")
}

/// The key of a name, or an error naming the empty one.
pub fn key_of(name: &str) -> io::Result<u64> {
    let k = key(name);
    if name.trim().is_empty() || k == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty model name"));
    }
    Ok(k)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_player_key_is_the_one_kerosene_checked() {
        assert_eq!(key("player_story000_00"), 0x6B13_B6B4_3F95_9856);
    }

    #[test]
    fn lower_case_and_upper_case_are_the_same_model() {
        assert_eq!(key("Banshee"), key("banshee"));
    }

    #[test]
    fn a_hex_name_is_itself() {
        assert_eq!(key("0x6B13B6B43F959856"), 0x6B13_B6B4_3F95_9856);
    }

    #[test]
    fn a_long_name_uses_whole_blocks() {
        // Crosses one 16-byte block and a tail.
        assert_ne!(key("a_m_y_aa_touristglam_casual_heavy_mid_00"), 0);
        assert_eq!(
            key("a_m_y_aa_touristglam_casual_heavy_mid_00"),
            key("A_M_Y_AA_TOURISTGLAM_CASUAL_HEAVY_MID_00")
        );
    }
}
