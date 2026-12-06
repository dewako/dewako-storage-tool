# Speed test

On the **Self-test** tab, under the drive's own self-test. It measures how fast the selected drive reads and writes. A speedometer shows the live speed while each test runs, and the results fill a table beside it: one row per test, read and write side by side. It follows the app's light and dark themes.

## What it runs

Each test runs for the chosen time (3, 5 or 10 seconds) with several requests in flight, using native overlapped I/O on an I/O completion port, unbuffered (`FILE_FLAG_NO_BUFFERING`), so Windows' file cache does not inflate the numbers.

| Test | Block | Queue depth |
|---|---|---|
| Sequential read | 1 MB | 8 |
| Sequential read | 1 MB | 1 |
| Random read | 4 KB | 32 |
| Random read | 4 KB | 1 |
| Sequential write | 1 MB | 8 |
| Sequential write | 1 MB | 1 |
| Random write | 4 KB | 32 |
| Random write | 4 KB | 1 |

For each test the table shows MB/s, IOPS, average latency and p99 latency; pointing at the latency shows p50, p99.9, maximum and the app's CPU use. While a test runs, the speedometer shows the live speed and IOPS, with a speed-over-time trace sampled every 200 ms. **Copy results** puts all of it on the clipboard as text.

## Results stay on the speedometer

When a test ends, the speedometer keeps showing a result instead of dropping back to zero: the first test by default. Click any result in the table to show it on the dial (reads in blue, writes in orange). The last results are saved per drive (by serial number) and come back when you switch tabs or restart the app, under **Last test** with the date, target and time per test.

## PDF report

**Save PDF report…** writes the last results to a PDF of your choice. The app draws the PDF itself; no other program is needed.

- Page 1: the drive's details, a speedometer for every test (reads, then writes, on one shared scale), the results table (MB/s, IOPS, latency, p99) and a latency and CPU table (mean, p50, p99, p99.9, maximum, CPU, seconds).
- Page 2: the speed-over-time chart of every test and, if it was run, the read speed across the drive.

The dials and charts are vector drawings, so they stay sharp when zoomed or printed.

**Read across the drive** (optional) reads 32 MB at 64 places from the start to the end of the raw disk and graphs the speed by position. On hard drives this shows the outer tracks being faster than the inner ones.

## Where it writes: never on the disk itself

- **Test file on a volume** (the default when the drive has a volume with a letter): the app creates a new hidden file, `X:\DewakoSpeedTest-<process id>.tmp`, of the chosen size (256 MB, 1 GB or 4 GB). It fills the file once, so reads find real data on the drive rather than unwritten space, then runs the tests on it. The file is opened with `FILE_FLAG_DELETE_ON_CLOSE`, so Windows deletes it when the test ends, even if the app is closed or stops. It is created with `CREATE_NEW`, so an existing file is never touched. The test needs the file size plus 512 MB free.
- **Raw disk, read-only**: the reads run on the whole disk; no write tests are offered. Needs administrator rights. On SSDs, areas that were never written can read faster than real data, so the test-file mode gives more representative numbers.

The app never writes to a disk directly.

## Results on the development computer (2026-12-06)

Samsung MZVKW512HMJP NVMe, 256 MB test file on D:, 3 seconds per test, from the app:

| Test | MB/s | IOPS | Latency mean / p99 |
|---|---|---|---|
| Sequential read 1 MB, Q8 | 3339 | 3.2k | 2.51 / 3.11 ms |
| Sequential read 1 MB, Q1 | 2126 | 2.0k | 493 µs / 1.36 ms |
| Random read 4 KB, Q32 | 471 | 115.0k | 278 / 502 µs |
| Random read 4 KB, Q1 | 43.9 | 10.7k | 93 / 210 µs |
| Sequential write 1 MB, Q8 | 1665 | 1.6k | 5.03 / 7.53 ms |
| Sequential write 1 MB, Q1 | 1409 | 1.3k | 743 µs / 1.05 ms |
| Random write 4 KB, Q32 | 375 | 91.6k | 349 / 611 µs |
| Random write 4 KB, Q1 | 98.7 | 24.1k | 41 / 142 µs |

A 256 MB file is small enough to sit in some drives' own cache; larger files give steadier write numbers.

## Tests

`cargo test` covers the offsets (inside the region, block-aligned), the summary figures, that a test file is read and written and then gone, that an existing file is never reused, that Stop cancels and drains every request quickly, and that a failed read is reported instead of hanging. `real_disk_read_only` (ignored; `DEWAKO_SPEED_DISK=n`) runs the read tests on a real disk. The PDF tests check that the cross-reference table points at every object, that stream lengths match, that text is escaped, that the numbers match the app's, and that a report is only saved to a `.pdf` path and only with results (`DEWAKO_KEEP_PDF=1` keeps the file to look at). `app/tests/speedMath.test.ts` covers the dial scale, needle angle and number formatting.
