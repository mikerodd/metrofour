//! Bundler wrapper: runs nice-plug's xtask, then drops a `moduleinfo.json`
//! into the bundle.
//!
//! nice-plug's bundler creates the `.vst3` payload directory but no
//! `moduleinfo.json`. Several hosts (including spaph's `plugin scan`) index
//! bundles by that file, so we generate a minimal valid one here. The CID is
//! the hex encoding of the plugin's 16-byte `VST3_CLASS_ID`
//! (`"MetroFourMetron1"` in `crates/metrofour/src/lib.rs`) — keep them in sync.

const MODULEINFO_JSON: &str = r#"{
  "Name": "MetroFour",
  "Version": "0.1.0",
  "Factory Info": {
    "Vendor": "MetroFour",
    "URL": "",
    "E-Mail": "",
    "Flags": {
      "Unicode": true,
      "Classes Discardable": false,
      "Component Non Discardable": false
    }
  },
  "Classes": [
    {
      "CID": "4D6574726F466F75724D6574726F6E31",
      "Category": "Audio Module Class",
      "Name": "MetroFour",
      "Vendor": "MetroFour",
      "Version": "0.1.0",
      "SDKVersion": "VST 3.8.1",
      "Sub Categories": [
        "Instrument",
        "Tools"
      ],
      "Class Flags": 0,
      "Cardinality": 2147483647,
      "Snapshots": []
    }
  ]
}
"#;

fn write_moduleinfo() -> nice_plug_xtask::Result<()> {
    let bundle = std::path::Path::new("target/bundled/metrofour.vst3");
    if !bundle.is_dir() {
        // Bundling something else (or nothing): nothing to annotate.
        return Ok(());
    }
    let resources = bundle.join("Contents/Resources");
    std::fs::create_dir_all(&resources)?;
    let dest = resources.join("moduleinfo.json");
    std::fs::write(&dest, MODULEINFO_JSON)?;
    println!("Wrote {}", dest.display());
    Ok(())
}

fn main() -> nice_plug_xtask::Result<()> {
    let is_bundle = std::env::args().nth(1).as_deref() == Some("bundle");
    let result = nice_plug_xtask::main();
    if is_bundle && result.is_ok() {
        write_moduleinfo()?;
    }
    result
}
