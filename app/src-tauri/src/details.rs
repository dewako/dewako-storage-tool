//! Everything a drive says about itself, for the Information screen. All of it is read only:
//! Windows' own device properties, smartctl's identity query and, for NVMe, the
//! controller's identify page.

use serde::Serialize;
use serde_json::Value;

#[derive(Serialize)]
pub struct Section {
    title: &'static str,
    rows: Vec<(String, String)>,
}

#[derive(Default)]
struct Rows(Vec<(String, String)>);

impl Rows {
    fn add(&mut self, name: &str, value: impl Into<String>) {
        let value = value.into();
        if !value.trim().is_empty() {
            self.0.push((name.into(), value.trim().into()));
        }
    }
    fn yes(&mut self, name: &str, on: bool) {
        self.add(name, if on { "Supported" } else { "Not supported" });
    }
}

fn section(title: &'static str, rows: Rows) -> Option<Section> {
    (!rows.0.is_empty()).then_some(Section { title, rows: rows.0 })
}

/// The part of a PNP id after `key`, such as the four digits after `VEN_`.
fn id_part<'a>(id: &'a str, key: &str) -> Option<&'a str> {
    id.split_once(key).and_then(|(_, rest)| rest.get(..4))
}

/// The disk and every device above it, up to the controller on the PCI bus.
#[cfg(windows)]
fn device_chain(number: u32) -> Vec<Value> {
    // The only thing put into the script is the disk's number.
    let script = format!(
        "$ErrorActionPreference='SilentlyContinue'; $d=Get-CimInstance Win32_DiskDrive -Filter 'Index={number}'; $p=$d.PNPDeviceID; \
         $keys='Parent','FriendlyName','DeviceDesc','DriverVersion','DriverDate','LocationInfo','Service','RemovalPolicy'; \
         $keys=@($keys|%{{\"DEVPKEY_Device_$_\"}})+@('CurrentLinkSpeed','CurrentLinkWidth','MaxLinkSpeed','MaxLinkWidth'|%{{\"DEVPKEY_PciDevice_$_\"}}); \
         $out=@(); while($p -and $out.Count -lt 8){{ $o=@{{id=$p}}; Get-PnpDeviceProperty -InstanceId $p -KeyName $keys|?{{$_.Type -ne 'Empty'}}|%{{ \
         $v=$_.Data; if($v -is [datetime]){{$v=$v.ToString('yyyy-MM-dd')}}; $o[($_.KeyName -replace '^DEVPKEY_[A-Za-z]+_','')]=$v }}; \
         $out+=$o; if($p -like 'PCI\\*'){{break}}; $p=$o['Parent'] }}; ConvertTo-Json -Compress -InputObject @($out)"
    );
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let powershell = format!(r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe");
    crate::run_hidden(&powershell, &["-NoProfile", "-NonInteractive", "-Command", &script])
        .ok()
        .and_then(|out| serde_json::from_slice::<Vec<Value>>(&out.stdout).ok())
        .unwrap_or_default()
}

/// The USB vendor and product ids of the enclosure the disk sits in.
#[cfg(windows)]
pub fn usb_id(number: u32) -> Option<(u16, u16)> {
    usb_ids(&device_chain(number))
}

fn usb_ids(chain: &[Value]) -> Option<(u16, u16)> {
    let id = chain.iter().filter_map(|d| d["id"].as_str()).find(|id| id.starts_with("USB\\VID_"))?;
    let hex = |key: &str| u16::from_str_radix(id_part(id, key)?, 16).ok();
    Some((hex("VID_")?, hex("PID_")?))
}

/// The 4096 byte page in which an NVMe controller describes itself.
#[cfg(windows)]
fn nvme_identify(number: u32) -> Option<Vec<u8>> {
    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
    // STORAGE_PROPERTY_QUERY (adapter, protocol specific), then STORAGE_PROTOCOL_SPECIFIC_DATA:
    // NVMe, identify, CNS 1 (controller), data 40 bytes on, 4096 long.
    let words: [u32; 12] = [49, 0, 3, 1, 1, 0, 40, 4096, 0, 0, 0, 0];
    let mut input: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    input.resize(input.len() + 4096, 0);
    let disk = crate::disks::sys::query_handle(&format!(r"\\.\PhysicalDrive{number}")).ok()?;
    let out = crate::disks::sys::ioctl(&disk, IOCTL_STORAGE_QUERY_PROPERTY, &input, input.len()).ok()?;
    out.get(48..48 + 4096).map(<[u8]>::to_vec)
}

/// The NVMe properties and features out of the identify page.
fn nvme_sections(id: &[u8]) -> Vec<Section> {
    let byte = |at: usize| id[at] as u64;
    let word = |at: usize| u16::from_le_bytes([id[at], id[at + 1]]) as u64;
    let long = |at: usize| word(at) | word(at + 2) << 16;
    let bit = |value: u64, n: u32| value & (1 << n) != 0;

    let mut p = Rows::default();
    let version = long(80);
    if version > 0 {
        p.add("NVMe standard version", format!("{}.{}", version >> 16, (version >> 8) & 0xff));
    }
    p.add("PCI vendor ID (VID)", format!("0x{:04X}", word(0)));
    p.add("PCI subsystem vendor ID (SSVID)", format!("0x{:04X}", word(2)));
    p.add("IEEE OUI identifier", format!("{:02X}-{:02X}-{:02X}", id[75], id[74], id[73]));
    p.add("Recommended arbitration burst (RAB)", byte(72).to_string());
    p.add("Multi-interface capabilities", byte(76).to_string());
    p.add("Maximum data transfer size", match byte(77) {
        0 => "No limit".to_string(),
        n if n < 32 => format!("{} pages ({n})", 1u64 << n),
        n => n.to_string(),
    });
    // These counts are stored as one less than they mean.
    p.add("Abort command limit", (byte(258) + 1).to_string());
    p.add("Asynchronous event request limit", (byte(259) + 1).to_string());
    p.add("Firmware slots", ((byte(260) >> 1) & 7).to_string());
    p.add("Maximum error log page entries", (byte(262) + 1).to_string());
    p.add("Power states", (byte(263) + 1).to_string());
    p.add("Admin vendor specific command format", byte(264).to_string());
    let sizes = |b: u64| format!("Max: {}, Min: {}", 1u64 << (b >> 4), 1u64 << (b & 15));
    p.add("Submission queue entry size", sizes(byte(512)));
    p.add("Completion queue entry size", sizes(byte(513)));
    p.add("Number of namespaces", long(516).to_string());
    let power = word(2048);
    if power > 0 {
        let milliwatts = if byte(2051) & 1 != 0 { power / 10 } else { power * 10 };
        p.add("Maximum power (mW)", milliwatts.to_string());
    }

    let mut f = Rows::default();
    let admin = word(256);
    f.yes("Doorbell buffer config", bit(admin, 8));
    f.yes("Virtualization management", bit(admin, 7));
    f.yes("NVMe-MI send/receive", bit(admin, 6));
    f.yes("Directives", bit(admin, 5));
    f.yes("Device self-test", bit(admin, 4));
    if bit(admin, 4) {
        f.add("Extended self-test estimated time", format!("{} minutes", word(316)));
        f.add("Only one device self-test at a time", if byte(318) & 1 != 0 { "Yes" } else { "No" });
    }
    f.yes("Namespace management", bit(admin, 3));
    f.yes("Firmware activate and download", bit(admin, 2));
    f.yes("Format NVM", bit(admin, 1));
    f.yes("Security send and receive", bit(admin, 0));
    f.yes("Firmware activation without reset", bit(byte(260), 4));
    f.add("First firmware slot read only", if bit(byte(260), 0) { "Yes" } else { "No" });
    f.yes("Command effects log page", bit(byte(261), 1));
    f.yes("SMART information per namespace", bit(byte(261), 0));
    let nvm = word(520);
    f.yes("Reservations", bit(nvm, 5));
    f.yes("Save and select fields", bit(nvm, 4));
    f.yes("Write zeroes", bit(nvm, 3));
    f.yes("Dataset management command", bit(nvm, 2));
    f.yes("Write uncorrectable command", bit(nvm, 1));
    f.yes("Compare command", bit(nvm, 0));
    f.yes("Compare and write fused operation", bit(word(522), 0));
    f.yes("Cryptographic erase", bit(byte(524), 2));
    f.yes("Secure erase all namespaces", bit(byte(524), 1));
    f.yes("Format all namespaces", bit(byte(524), 0));
    f.add("Volatile write cache present", if byte(525) & 1 != 0 { "Yes" } else { "No" });
    f.yes("Autonomous power state transitions", byte(265) & 1 != 0);
    f.yes("Atomic compare and write unit", word(532) != 0);
    f.yes("Scatter gather list (SGL)", long(536) & 3 != 0);
    f.yes("Host controlled thermal management", word(322) & 1 != 0);
    for (name, at) in [("Warning temperature", 266), ("Critical temperature", 268),
        ("Minimum thermal management temperature", 324), ("Maximum thermal management temperature", 326)]
    {
        let kelvin = word(at);
        if kelvin > 273 {
            f.add(name, format!("{kelvin} K ({} °C)", kelvin - 273));
        }
    }
    [section("NVMe properties", p), section("NVMe features", f)].into_iter().flatten().collect()
}

/// The words of `smartctl --identify=w`: lines such as `  49      -     0x2f00   Capabilities`.
fn ata_words(text: &str) -> std::collections::BTreeMap<u16, u16> {
    text.lines()
        .filter_map(|line| {
            let mut part = line.split_whitespace();
            let (number, dash, value) = (part.next()?, part.next()?, part.next()?);
            if dash != "-" {
                return None;
            }
            Some((number.parse().ok()?, u16::from_str_radix(value.strip_prefix("0x")?, 16).ok()?))
        })
        .collect()
}

/// ATA information and features, from the identity smartctl read and the raw identify words.
fn ata_sections(j: &Value, words: &std::collections::BTreeMap<u16, u16>) -> Vec<Section> {
    let word = |n: u16| words.get(&n).copied().filter(|w| *w != 0xffff);
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    let number = |v: &Value| v.as_u64().map(|n| n.to_string()).unwrap_or_default();

    let mut a = Rows::default();
    for (name, at) in [("Cylinders", 1), ("Heads", 3), ("Sectors per track", 6)] {
        if let Some(v) = word(at) {
            a.add(name, v.to_string());
        }
    }
    a.add("ATA revision", text(&j["ata_version"]["string"]));
    a.add("Transport version", text(&j["sata_version"]["string"]));
    a.add("Total sectors", number(&j["user_capacity"]["blocks"]));
    a.add("Bytes per logical sector", number(&j["logical_block_size"]));
    a.add("Bytes per physical sector", number(&j["physical_block_size"]));
    if let Some(v) = word(47) {
        a.add("Multiple sectors", (v & 0xff).to_string());
    }
    if let Some(v) = word(22) {
        a.add("Error correction bytes", v.to_string());
    }
    if let Some(bytes) = j["user_capacity"]["bytes"].as_u64() {
        a.add("Unformatted capacity", format!("{} MB", bytes >> 20));
    }
    if let Some(v) = word(64) {
        a.add("Maximum PIO mode", if v & 2 != 0 { "4" } else if v & 1 != 0 { "3" } else { "2" });
    }
    let highest = |bits: u16| (0..8).rev().find(|n| bits & (1 << n) != 0);
    if let Some(mode) = word(63).and_then(|v| highest(v & 0x7)) {
        a.add("Maximum multiword DMA mode", mode.to_string());
    }
    if let Some(mode) = word(88).and_then(|v| highest(v & 0x7f)) {
        a.add("Maximum UDMA mode", mode.to_string());
    }
    a.add("Highest possible transfer rate", text(&j["interface_speed"]["max"]["string"]));
    a.add("Negotiated transfer rate", text(&j["interface_speed"]["current"]["string"]));
    for (name, at) in [("Minimum multiword DMA transfer time", 65), ("Recommended multiword DMA transfer time", 66),
        ("Minimum PIO transfer time without IORDY", 67), ("Minimum PIO transfer time with IORDY", 68)]
    {
        if let Some(v) = word(at).filter(|v| *v > 0) {
            a.add(name, format!("{v} ns"));
        }
    }
    a.add("Form factor", text(&j["form_factor"]["name"]));
    match j["rotation_rate"].as_u64() {
        Some(0) => a.add("Rotation rate", "Solid state drive"),
        Some(rpm) => a.add("Rotation rate", format!("{rpm} rpm")),
        None => {}
    }

    let mut f = Rows::default();
    for (name, at, bit) in [("SMART", 82, 0), ("Security mode", 82, 1), ("Power management", 82, 3),
        ("Write cache", 82, 5), ("Look-ahead", 82, 6), ("Download microcode", 83, 0),
        ("Advanced power management", 83, 3), ("48-bit addressing", 83, 10), ("Native command queuing", 76, 8),
        ("TRIM", 169, 0)]
    {
        if let Some(v) = word(at) {
            f.yes(name, v & (1 << bit) != 0);
        }
    }
    if let Some(v) = word(75).filter(|_| word(76).is_some_and(|v| v & 0x100 != 0)) {
        f.add("Queue depth", ((v & 0x1f) + 1).to_string());
    }
    [section("ATA information", a), section("ATA features", f)].into_iter().flatten().collect()
}

/// The summary every drive has, whatever it is.
fn summary(number: u32, bus: &str, chain: &[Value], identity: &Value, facts: &Value) -> Option<Section> {
    let field = |v: &Value, key: &str| v[key].as_str().unwrap_or("").to_string();
    let disk = chain.first().cloned().unwrap_or_default();
    let usb = chain.iter().find(|d| field(d, "id").starts_with("USB\\VID_"));
    let controller = chain.iter().find(|d| field(d, "id").starts_with("PCI\\"));

    let mut r = Rows::default();
    r.add("Disk number", number.to_string());
    let protocol = match usb.map(|u| field(u, "Service")) {
        Some(s) if s.eq_ignore_ascii_case("UASPStor") => "USB Attached SCSI (UASP)".to_string(),
        Some(_) => "USB mass storage".to_string(),
        None => bus.to_string(),
    };
    r.add("Interface", protocol);
    if let Some(u) = usb {
        let id = field(u, "id");
        if let (Some(vid), Some(pid)) = (id_part(&id, "VID_"), id_part(&id, "PID_")) {
            r.add("Vendor information", format!("VID: {vid}, PID: {pid}"));
        }
        r.add("USB device name", field(&disk, "FriendlyName"));
    }
    if let Some(c) = controller {
        let id = field(c, "id");
        let mut name = field(c, "FriendlyName");
        if name.is_empty() {
            name = field(c, "DeviceDesc");
        }
        if let (Some(ven), Some(dev)) = (id_part(&id, "VEN_"), id_part(&id, "DEV_")) {
            name += &format!(" [VEN: {ven}, DEV: {dev}]");
        }
        let (version, date) = (field(c, "DriverVersion"), field(c, "DriverDate"));
        if !version.is_empty() {
            name += &format!(" Version: {version}, {date}");
        }
        r.add("Disk controller", name);
        r.add("Controller location", field(c, "LocationInfo"));
        let link = |speed: &str, width: &str| match (c[speed].as_u64(), c[width].as_u64()) {
            (Some(s), Some(w)) if s > 0 && bus == "NVMe" => format!("PCIe {s}.0 x{w}"),
            _ => String::new(),
        };
        r.add("Highest possible transfer rate", link("MaxLinkSpeed", "MaxLinkWidth"));
        r.add("Negotiated transfer rate", link("CurrentLinkSpeed", "CurrentLinkWidth"));
    }
    r.add("Disk location", field(&disk, "LocationInfo"));
    let or_fact = |own: &str, fact: &str| identity[own].as_str().map(String::from).unwrap_or_else(|| field(facts, fact));
    r.add("Model ID", or_fact("model_name", "name"));
    r.add("Firmware revision", or_fact("firmware_version", "firmware"));
    r.add("Serial number", or_fact("serial_number", "serial"));
    if let Some(bytes) = facts["size"].as_u64() {
        r.add("Total size", format!("{} MB", bytes >> 20));
    }
    r.add("Device type", match disk["RemovalPolicy"].as_u64() {
        Some(1) => "Fixed disk",
        Some(2) => "Removable, remove safely first",
        Some(3) => "Removable, surprise removal possible",
        _ => "",
    });
    let volumes = facts["volumes"].as_array().into_iter().flatten()
        .map(|v| format!("{} [{}]", field(v, "letter"), field(v, "label")))
        .collect::<Vec<_>>();
    r.add("Logical drives", volumes.join(", "));
    section("Summary", r)
}

/// `facts` is the entry `list_drives` gave for this disk.
#[cfg(windows)]
pub fn read(number: u32, bus: &str, facts: &Value, known: Option<&str>) -> Vec<Section> {
    let device = format!("/dev/pd{number}");
    // A USB drive is only spoken to through a bridge type that has already worked for it, and
    // card readers answer the identity query with nonsense, so they are left to Windows.
    let ask = matches!(bus, "NVMe" | "SATA" | "ATA" | "RAID") || (bus == "USB" && known.is_some());
    let smartctl = |query: &[&str]| {
        let mut args = query.to_vec();
        if let Some(kind) = known {
            args.extend(["-d", kind]);
        }
        args.push(&device);
        crate::smartctl(&args).ok().map(|out| out.stdout)
    };
    let identity: Value = ask
        .then(|| smartctl(&["-j", "-i"]))
        .flatten()
        .and_then(|out| serde_json::from_slice(&out).ok())
        .unwrap_or_default();

    let mut sections: Vec<Section> = summary(number, bus, &device_chain(number), &identity, facts).into_iter().collect();
    if bus == "NVMe" {
        if let Some(page) = nvme_identify(number) {
            sections.extend(nvme_sections(&page));
        }
    } else if identity["ata_version"].is_object() {
        let words = smartctl(&["--identify=w"]).map(|out| ata_words(&String::from_utf8_lossy(&out))).unwrap_or_default();
        sections.extend(ata_sections(&identity, &words));
    }
    sections
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn value<'a>(sections: &'a [Section], name: &str) -> &'a str {
        sections.iter().flat_map(|s| &s.rows).find(|r| r.0 == name).map(|r| r.1.as_str()).unwrap_or("")
    }

    #[test]
    fn the_nvme_identify_page_is_decoded() {
        let mut page = vec![0u8; 4096];
        page[0..2].copy_from_slice(&0x8086u16.to_le_bytes());
        page[73..76].copy_from_slice(&[0x5c, 0xd2, 0xe4]);
        page[77] = 6;
        page[80..84].copy_from_slice(&0x0001_0300u32.to_le_bytes());
        page[256] = 0b0001_0111;
        page[512] = 0x66;
        page[2048..2050].copy_from_slice(&900u16.to_le_bytes());
        let s = nvme_sections(&page);
        assert_eq!(value(&s, "NVMe standard version"), "1.3");
        assert_eq!(value(&s, "PCI vendor ID (VID)"), "0x8086");
        assert_eq!(value(&s, "IEEE OUI identifier"), "E4-D2-5C");
        assert_eq!(value(&s, "Maximum data transfer size"), "64 pages (6)");
        assert_eq!(value(&s, "Submission queue entry size"), "Max: 64, Min: 64");
        assert_eq!(value(&s, "Maximum power (mW)"), "9000");
        assert_eq!(value(&s, "Device self-test"), "Supported");
        assert_eq!(value(&s, "Namespace management"), "Not supported");
    }

    #[test]
    fn ata_words_are_read_and_decoded() {
        let words = ata_words("   1      -     0x3fff   Cylinders\n  1     15:8  0x80  bits\n  10-13   .     0x5457 \"TW\"\n  76      -     0x0100   SATA\n  75      -     0x001f   Depth\n");
        assert_eq!(words.get(&1), Some(&0x3fff));
        let s = ata_sections(&json!({"ata_version": {"string": "ACS-2"}}), &words);
        assert_eq!(value(&s, "Cylinders"), "16383");
        assert_eq!(value(&s, "Native command queuing"), "Supported");
        assert_eq!(value(&s, "Queue depth"), "32");
    }

    #[test]
    fn a_usb_summary_names_the_bridge_and_the_drive() {
        let chain = [json!({"id": "SCSI\\DISK&X", "FriendlyName": "JMS578 Disk", "RemovalPolicy": 3}),
            json!({"id": "USB\\VID_152D&PID_0583\\1", "Service": "UASPStor"})];
        let s = summary(3, "USB", &chain, &json!({"model_name": "INTEL SSD"}), &json!({"name": "JMS 578"}));
        let s: Vec<Section> = s.into_iter().collect();
        assert_eq!(value(&s, "Interface"), "USB Attached SCSI (UASP)");
        assert_eq!(value(&s, "Vendor information"), "VID: 152D, PID: 0583");
        assert_eq!(value(&s, "Model ID"), "INTEL SSD");
        assert_eq!(usb_ids(&chain), Some((0x152d, 0x0583)));
    }

    /// Reads this computer's disks, read only:
    /// `cargo test real_details -- --ignored --nocapture` (as administrator).
    #[test]
    #[ignore]
    fn real_details() {
        for disk in crate::disks::drives().as_array().into_iter().flatten() {
            let id = disk["id"].as_u64().unwrap() as u32;
            let bus = disk["bus"].as_str().unwrap_or("");
            let known = (bus == "USB").then_some("sat");
            for s in read(id, bus, disk, known) {
                println!("--- disk {id} {}", s.title);
                for (k, v) in s.rows {
                    println!("{k}: {v}");
                }
            }
        }
    }
}
