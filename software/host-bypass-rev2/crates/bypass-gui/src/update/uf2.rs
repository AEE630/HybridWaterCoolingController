use bypass_core::protocol::v2::message::{FirmwareInfo, FirmwareVariant};
use std::collections::HashSet;

const BLOCK: usize = 512;
const PAGE: u32 = 256;
const FLASH_START: u32 = 0x1000_0000;
// The rp2040_v2 PlatformIO link layout reserves the last 16 KiB plus 4 KiB EEPROM.
const JOURNAL_START: u32 = 0x101F_B000;
pub(super) const MAX_UF2_BYTES: usize =
    (JOURNAL_START - FLASH_START) as usize * BLOCK / PAGE as usize;

pub(super) fn validate(image: &[u8]) -> Result<FirmwareInfo, String> {
    let count = image.len() / BLOCK;
    let refusal = || "firmware_invalid_uf2".to_owned();
    if count == 0 || image.len() > MAX_UF2_BYTES || image.len() % BLOCK != 0 {
        return Err(refusal());
    }

    let mut pages = HashSet::with_capacity(count);
    let mut blocks = HashSet::with_capacity(count);
    let mut profile = None;
    for block in image.chunks_exact(BLOCK) {
        let word = |offset| u32::from_le_bytes(block[offset..offset + 4].try_into().unwrap());
        let address = word(12);
        if word(0) != 0x0A32_4655
            || word(4) != 0x9E5D_5157
            || word(508) != 0x0AB1_6F30
            || word(8) != 0x2000
            || word(28) != 0xE48B_FF56
            || word(16) != PAGE
            || !(FLASH_START..JOURNAL_START).contains(&address)
            || address % PAGE != 0
            || word(24) as usize != count
            || word(20) as usize >= count
            || !blocks.insert(word(20))
            || !pages.insert(address)
        {
            return Err(refusal());
        }
        for record in block[32..32 + PAGE as usize].chunks_exact(32) {
            if &record[..16] != b"HWCC:rp2040_v2B\0" {
                continue;
            }
            if profile.is_some() || record[22] > 1 {
                return Err(refusal());
            }
            let version = [16, 18, 20].map(|i| u16::from_le_bytes([record[i], record[i + 1]]));
            profile = Some(FirmwareInfo {
                version,
                outputs_confirmed: record[22] == 1,
                variant: FirmwareVariant::from_wire(record[23]),
            });
        }
    }
    if !pages.contains(&FLASH_START) || !pages.contains(&(FLASH_START + PAGE)) {
        return Err(refusal());
    }
    profile.ok_or_else(refusal)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(address: u32, number: u32) -> [u8; BLOCK] {
        let mut block = [0; BLOCK];
        for (offset, value) in [
            (0, 0x0A32_4655_u32),
            (4, 0x9E5D_5157),
            (8, 0x2000),
            (12, address),
            (16, PAGE),
            (20, number),
            (24, 2),
            (28, 0xE48B_FF56),
            (508, 0x0AB1_6F30),
        ] {
            block[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        block
    }

    #[test]
    fn accepts_program_pages_and_rejects_journal_writes_and_duplicate_blocks() {
        let mut boot = block(FLASH_START, 0);
        assert!(validate(&[boot, block(FLASH_START + PAGE, 1)].concat()).is_err());
        boot[32..48].copy_from_slice(b"HWCC:rp2040_v2B\0");
        boot[32 + 23] = FirmwareVariant::Headless as u8;
        assert_eq!(
            validate(&[boot, block(FLASH_START + PAGE, 1)].concat()).unwrap().variant,
            Some(FirmwareVariant::Headless)
        );
        let mut duplicate = block(FLASH_START + PAGE, 1);
        duplicate[32..64].copy_from_slice(&boot[32..64]);
        assert!(validate(&[boot, duplicate].concat()).is_err());
        assert!(validate(&[boot, block(JOURNAL_START, 1)].concat()).is_err());
        assert!(validate(&[boot, block(FLASH_START + PAGE, 0)].concat()).is_err());
        assert!(validate(&[boot, block(FLASH_START, 1)].concat()).is_err());
        assert!(validate(&boot).is_err());
    }
}
