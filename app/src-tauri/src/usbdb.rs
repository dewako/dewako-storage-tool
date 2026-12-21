//! Which smartctl query type suits a USB enclosure, looked up by its USB ids in the drive
//! database that comes with smartmontools. No list of chips is kept here, and looking one
//! up sends the drive nothing.

use regex::Regex;

/// The quoted strings of each `{ ... }` entry, with comments left out.
fn entries(database: &str) -> Vec<Vec<String>> {
    let mut found = Vec::new();
    let mut entry: Option<Vec<String>> = None;
    let mut chars = database.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '/' if chars.peek() == Some(&'/') => while chars.next().is_some_and(|c| c != '\n') {},
            '/' if chars.peek() == Some(&'*') => {
                let mut last = ' ';
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
            }
            '{' => entry = Some(Vec::new()),
            '}' => found.extend(entry.take()),
            '"' => {
                let mut text = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        // The C escape is undone, so `\\.` stays the pattern `\.`.
                        '\\' => text.extend(chars.next()),
                        c => text.push(c),
                    }
                }
                if let Some(e) = &mut entry {
                    e.push(text);
                }
            }
            _ => {}
        }
    }
    found
}

/// The query types the database gives for `0xVVVV:0xPPPP`, in its own order.
pub fn types(database: &str, vendor: u16, product: u16) -> Vec<String> {
    let id = format!("0x{vendor:04x}:0x{product:04x}");
    let mut kinds: Vec<String> = Vec::new();
    for entry in entries(database) {
        // A USB entry: "USB: ...", ids, firmware, warning, "-d type".
        let [family, ids, .., preset] = entry.as_slice() else { continue };
        if !family.starts_with("USB:") || !Regex::new(&format!("^(?:{ids})$")).is_ok_and(|r| r.is_match(&id)) {
            continue;
        }
        let Some(named) = preset.strip_prefix("-d ").and_then(|p| p.split_whitespace().next()) else { continue };
        for kind in named.split('/') {
            if !kinds.iter().any(|k| k == kind) {
                kinds.push(kind.to_string());
            }
        }
    }
    kinds
}

/// `types` from the installed database: an updated copy in place of the one shipped with it.
pub fn installed_types(vendor: u16, product: u16) -> Vec<String> {
    let programs = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
    ["drivedb.h", "drivedb.h.dist"]
        .iter()
        .find_map(|name| std::fs::read_to_string(format!(r"{programs}\smartmontools\bin\{name}")).ok())
        .map(|database| types(&database, vendor, product))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATABASE: &str = r#"
  { "USB: ; Realtek RTL9210", // USB->PCIe (NVMe) "quoted"
    "0x0bda:0x9210",
    "", // 0x2100
    "",
    "-d sntrealtek"
  },
  { "USB: ; JMicron", "0x152d:0x[0a]583", "", "", "-d sntjmicron" },
  { "USB: ; unsupported", "0x1111:0x2222", "", "", "" },
  { "USB: ; either", "0x(0bda|2eb9):0x9211", "", "", "-d sntjmicron/sat" },
  { "USB: ; any", "0x0bda:0x....", "", "", "-d sat" },
  { "Some SSD", "0x0bda:0x9210", "", "", "-v 9,raw48" },
"#;

    #[test]
    fn an_enclosure_is_looked_up_by_its_ids() {
        // The exact entry comes first, then the maker's general one.
        assert_eq!(types(DATABASE, 0x0bda, 0x9210), ["sntrealtek", "sat"]);
        assert_eq!(types(DATABASE, 0x152d, 0xa583), ["sntjmicron"]);
        assert_eq!(types(DATABASE, 0x2eb9, 0x9211), ["sntjmicron", "sat"]);
        assert!(types(DATABASE, 0x1111, 0x2222).is_empty());
        assert!(types(DATABASE, 0x9999, 0x0001).is_empty());
    }

    /// `cargo test real_usb_database -- --ignored`, with smartmontools installed.
    #[test]
    #[ignore]
    fn real_usb_database() {
        assert_eq!(installed_types(0x0bda, 0x9210)[0], "sntrealtek");
        assert_eq!(installed_types(0x152d, 0x0578)[0], "sat");
    }
}
