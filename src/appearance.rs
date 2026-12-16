//! A snapshot is independent of the movement packets between wardrobe updates.
//! Each piece is an item hash and its pack, never a game pointer.
use serde::{Deserialize, Serialize};

pub const LIMIT: usize = 32;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Appearance {
    #[serde(with = "crate::proto::u64hex")]
    pub model: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outfit: Option<Outfit>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Outfit(pub [u64; LIMIT]);

impl Outfit {
    pub fn pieces(&self) -> impl Iterator<Item = u64> + '_ {
        self.0.iter().copied().take_while(|&piece| piece != 0)
    }

    /// Rotate through missing pieces so one asset that never loads cannot
    /// starve the rest of the outfit.
    pub fn missing_batch(&self, worn: &Self, cursor: &mut usize) -> impl Iterator<Item = u64> {
        let start = *cursor % LIMIT;
        let mut batch = [0; 4];
        let mut count = 0;
        for i in 0..LIMIT {
            let at = (start + i) % LIMIT;
            let piece = self.0[at];
            if piece == 0 || worn.includes(piece) {
                continue;
            }
            batch[count] = piece;
            count += 1;
            *cursor = (at + 1) % LIMIT;
            if count == batch.len() {
                break;
            }
        }
        batch.into_iter().take(count)
    }

    /// Compare the requested items with the ones the game actually kept.
    pub fn coverage(&self, worn: &Self) -> (usize, usize, usize) {
        let total = self.pieces().count();
        let matched = self.pieces().filter(|piece| worn.includes(*piece)).count();
        let extra = worn.pieces().filter(|piece| !self.includes(*piece)).count();
        (matched, total, extra)
    }

    pub fn includes(&self, piece: u64) -> bool {
        self.pieces()
            .any(|p| p as u32 == piece as u32 && (p == piece || piece >> 32 == 0 || p >> 32 == 0))
    }
}

impl Serialize for Outfit {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use std::fmt::Write;
        let mut text = String::new();
        for p in self.pieces() {
            write!(text, "{p:016X}").unwrap();
        }
        serializer.serialize_str(&text)
    }
}

impl<'de> Deserialize<'de> for Outfit {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let text = String::deserialize(d)?;
        if text.len() > LIMIT * 16
            || text.len() % 16 != 0
            || !text.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(D::Error::custom("invalid outfit"));
        }
        let mut outfit = Self::default();
        for i in 0..text.len() / 16 {
            let p =
                u64::from_str_radix(&text[i * 16..i * 16 + 16], 16).map_err(D::Error::custom)?;
            if p as u32 == 0 || outfit.pieces().any(|v| v as u32 == p as u32) {
                return Err(D::Error::custom("invalid or duplicate item"));
            }
            outfit.0[i] = p;
        }
        Ok(outfit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_precision_and_pack_changes() {
        let mut clothes = Outfit::default();
        clothes.0[..2].copy_from_slice(&[u64::MAX, 0xFEDCBA9800000001]);
        let look = Appearance {
            model: u64::MAX - 1,
            outfit: Some(clothes),
        };
        let text = serde_json::to_string(&look).unwrap();
        assert_eq!(serde_json::from_str::<Appearance>(&text).unwrap(), look);
        assert!(clothes.includes(1));
        assert!(!clothes.includes(0x1234567800000001));
    }

    #[test]
    fn pending_assets_do_not_block_later_pieces() {
        let mut want = Outfit::default();
        want.0[..6].copy_from_slice(&[1, 2, 3, 4, 5, 6]);
        let mut worn = Outfit::default();
        worn.0[0] = 3;
        let mut cursor = 0;
        assert_eq!(
            want.missing_batch(&worn, &mut cursor).collect::<Vec<_>>(),
            [1, 2, 4, 5]
        );
        assert_eq!(want.missing_batch(&worn, &mut cursor).next(), Some(6));
        assert_eq!(want.missing_batch(&want, &mut cursor).next(), None);
    }

    #[test]
    fn coverage_distinguishes_missing_extra_and_unknown_pack() {
        let mut wanted = Outfit::default();
        wanted.0[..2].copy_from_slice(&[1, 2]);
        let mut worn = Outfit::default();
        worn.0[..2].copy_from_slice(&[3, 0x1122334400000002]);
        assert_eq!(wanted.coverage(&worn), (1, 2, 1));
        assert_eq!(wanted.coverage(&wanted), (2, 2, 0));
    }

    #[test]
    fn reject_invalid_pieces_and_bound_work() {
        for text in [
            "0".repeat(16),
            "1".repeat(32),
            "1".repeat(16 * 33),
            "é".repeat(8),
            "A".into(),
        ] {
            assert!(serde_json::from_value::<Outfit>(serde_json::json!(text)).is_err());
        }
    }
}
