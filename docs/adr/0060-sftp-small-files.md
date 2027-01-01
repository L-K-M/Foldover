# ADR 0060: Fewer round trips for small SFTP files

Status: Implemented

## Context

A small file costs far more waiting than data. With default settings a new
one took seven round trips to a server: check the destination, create the
temporary, write, close, stat, rename, stat. Syncing modification times added
two, to set the time and stat again. Reading a file took four: open, data, end
probe, close with the trailing stat. At 10 ms per round trip, 400 files took
11 s to copy and 4 s to read again on the four copy workers and eight readers.

[ADR 0051](0051-batched-sftp-read-completion.md) sends a read's CLOSE and
LSTAT in one write. The action plan deferred reading several files per session
until a measurement showed that waiting, not packets, is the cost. It is:
the numbers below come from the same number of requests.

## Decision

Requests that do not need each other's answers go out in one write, and only
an exact set of answers counts. Anything else falls back to the separate
steps, so an unusual server costs time, never a check.

| Step | Sent together |
|---|---|
| Open up to four small files of one folder | OPEN for each |
| Read them | READ, one-byte end probe, CLOSE, LSTAT for each |
| Start a new file | LSTAT of the destination, OPEN of the temporary |
| Finish a file | last WRITE, CLOSE, SETSTAT of the times, LSTAT |
| Place it | RENAME, LSTAT of the placed file |

- **Small** means at most 32 KiB, which one READ answers. Larger files are
  read as before, and their uploads use the last three groups. The data of
  resumable uploads (ADR 0058) goes out as before.
- **Window.** Four files with four requests each fill the window of sixteen,
  so a server may answer in any order. Finishing an upload first collects
  enough WRITE answers to stay within it.
- **A read counts** only with data of exactly the listed size, an end probe
  that finds the end, and an LSTAT answered after both. The endpoint then
  hashes the data and compares the stat with the listing, as before. A file
  that misses any of this is read again alone.
- **CLOSE goes before LSTAT.** Version 3 has a server process requests for
  one file in order. Servers that read in parallel finish those reads at
  CLOSE, so a stat after it cannot predate the data.
- **An upload counts** only if every WRITE and the CLOSE succeeded. If the
  stat arrived early, the times or stat were refused, the server stored
  another time, or the file needs another mode, the separate metadata
  steps and their final stat follow.
- **The destination check still comes first.** If something is there, the
  temporary, still empty, is closed and removed, and the copy fails as
  before. RENAME does not replace in version 3, so a file that appears later
  is kept too. Names that have another Unicode spelling keep the separate
  steps, because finding them needs the folder's listing.
- **A lost connection fails every file of its group** at once. Reading one
  of them alone would wait for a new connection as long as the outage lasts,
  before the scan learned about it.

Root identity checks, commit sizes, the number of sessions and the number of
requests stay the same.

## Measurements

Release builds of `c5c3b55` and this change, run alternately on 2027-01-01 on
a shared Mac Studio (M4 Max, macOS 27, load average 10 to 22), against the
system's OpenSSH `sftp-server`. A local proxy held back every byte by half
the round trip in each direction. Files are 8 KiB, 1 KiB or empty. The second
run reads every file and finds nothing to change. Ranges of three runs, in
seconds:

| Files, round trip | First copy, before | After | Second run, before | After |
|---|---|---|---|---|
| 400, 10 ms | 10.7-11.1 | 5.1-5.4 | 3.8-4.0 | 1.4-1.5 |
| 1,000, 1 ms | 3.1-3.2 | 1.5 | 1.0-1.1 | 0.4 |
| 2,000, no delay | 0.79-0.87 | 0.71-0.76 | 0.11-0.14 | 0.10-0.12 |

Both builds sent 6,139 requests, 1,018 of them READs, for 500 files. This is
neither a LAN nor a NAS measurement.

## Verification

Wire tests cover the grouped requests, answers in reverse order, every refusal
and the window. Endpoint tests count round trips, and run copies and scans
through a proxy that refuses each request type in turn, rounds times, answers
short, stats too early, changes a file during the scan or drops the connection.
Each of fifteen deliberate faults in the new checks fails at least one test.

## Consequences

- A new small file takes three round trips, and four small files are read in
  two.
- Where stats prove unchanged files (ADR 0057) those files were not read
  anyway. There only copies, first scans and periodic rereads gain.
- If the server's umask differs from a synced mode, or the file is
  executable, setting the mode takes separate steps as before.
- A reader job holds up to four small files, and at most 128 KiB of their
  data. A folder's only small file takes two round trips by itself.
- A connection that drops between RENAME and its answer leaves the same
  uncertainty as before. Once the server confirms the rename, the copy
  belongs in the undo journal even if the final LSTAT is lost. An early
  LSTAT is retried, and a disconnect leaves the next scan to read the file.
