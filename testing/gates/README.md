# Write-gate integration checks

`app/src-tauri/src/gatecheck.rs` drives the three raw-write gates (bring a disk online,
interrupted-operation recovery, exFAT rollback) through real disk operations. **Virtual
disks only**: a step refuses any disk that does not report itself as one.

Build it for the recovery environment, which has no Visual C++ runtime:

```powershell
$env:RUSTFLAGS='-C target-feature=+crt-static'
cargo test --release --locked --manifest-path app/src-tauri/Cargo.toml --lib --no-run
```

In a VM booted from the recovery ISO, give each test disk its own size and run one step
per process: `GATE=<step>`, `GATE_DISK=<size in MB>`, `GATE_ACTION` for recovery steps,
`GATE_HOME` (folder of `testing/physical/hash-disk.ps1`) and `DEWAKO_DATA_DIR` (a folder
on a disk you allowed writing to), then
`app_lib-<hash>.exe gatecheck::step --exact --ignored --nocapture`.

Run the program from the RAM disk (X:), not from a disk a step takes offline: it crashes
when its own disk goes away. Never set `DEWAKO_WINPE=1` on an ordinary PC for this.

## Comparing a disk byte for byte

A refused step compares a hash of the whole disk before and after. Windows writes its own
bookkeeping to a mounted NTFS volume on a writable disk, also when it is only dismounted, so
the hash can change though the program wrote nothing:

* Give the clone, restore, partition-clone and create targets no file system.
* In `clone-same-id`, use a source that has not been allowed writing.

If a comparison fails, find the changed blocks and the files that hold them before deciding
whose writes they are.
