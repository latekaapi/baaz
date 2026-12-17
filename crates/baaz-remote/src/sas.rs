//! The short authentication string's emoji (spec §2.3 step 4).
//!
//! Pairing derives 4 SAS bytes on each side; each byte picks one line of
//! `remote/protocol/sas-emoji.txt` (line n = byte n, `<emoji> <name>`), the
//! table the phone reads too. Both people compare the 4 emoji.

const TABLE: &str = include_str!("../../../remote/protocol/sas-emoji.txt");

/// The table: (emoji, name) for byte 0..=255.
pub fn table() -> Vec<(&'static str, &'static str)> {
    TABLE.lines().filter_map(|line| line.split_once(' ')).collect()
}

/// The 4 emoji for 4 SAS bytes.
pub fn emoji(sas: [u8; 4]) -> [&'static str; 4] {
    let table = table();
    sas.map(|byte| table.get(byte as usize).map_or("?", |(emoji, _)| *emoji))
}

/// The 4 emoji's names, for screen readers.
pub fn names(sas: [u8; 4]) -> [&'static str; 4] {
    let table = table();
    sas.map(|byte| table.get(byte as usize).map_or("?", |(_, name)| *name))
}
