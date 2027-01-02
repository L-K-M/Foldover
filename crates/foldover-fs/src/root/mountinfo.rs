//! Where a Linux mount comes from, read from procfs. A network share
//! reports none of the changes other computers make, so it needs the
//! periodic check the engine gives SFTP folders, and its copies gain
//! from running side by side. Both follow from the question macOS answers
//! from `statfs`: where is this volume mounted from?
//!
//! ```text
//! /proc/self/fdinfo/7     mnt_id: 41
//! /proc/self/mountinfo    41 40 0:56 / /run/user/1000/gvfs rw,nosuid - fuse.gvfsd-fuse gvfsd-fuse rw
//!                         |  |  |    | |                   |         | |               |          |
//!                         |  |  |    | |                   |         | |               |          `- super options
//!                         |  |  |    | |                   |         | |               `- source
//!                         |  |  |    | |                   |         | `- type
//!                         |  |  |    | |                   |         `- separator
//!                         |  |  |    | |                   `- mount options
//!                         |  |  |    | `- mount point
//!                         |  |  |    `- root
//!                         |  |  `- major:minor
//!                         |  `- parent mount
//!                         `- mount ID, the mnt_id above
//! /proc/self/fd/7    ->   /run/user/1000/gvfs/smb-share:server=nas,share=photos
//! ```
//!
//! The mount ID names the mount whatever path the directory was opened
//! through, and procfs answers without touching the mounted filesystem,
//! so a share whose server is gone cannot stall the question.

#[cfg(target_os = "linux")]
use std::os::fd::{AsFd, AsRawFd};
use std::path::Path;

/// The one FUSE mount GVFS keeps every network place under.
const GVFS: &str = "fuse.gvfsd-fuse";

/// Filesystem types that hold another computer's folders, sorted. A FUSE
/// filesystem reports its type with a `fuse.` prefix, as `fuse.sshfs`
/// does; the prefix is dropped before the search.
const NETWORK_TYPES: [&str; 15] = [
    "9p",
    "afs",
    "ceph",
    "cifs",
    "coda",
    "davfs",
    "glusterfs",
    "lustre",
    "ncpfs",
    "nfs",
    "nfs4",
    "rclone",
    "smb3",
    "smbfs",
    "sshfs",
];

/// One line of `/proc/self/mountinfo`, with the fields used here.
#[derive(Debug, Eq, PartialEq)]
struct Mount {
    /// Mount point, with procfs's octal escapes decoded.
    point: String,
    /// Filesystem type, such as `ext4`, `cifs` or `fuse.gvfsd-fuse`.
    kind: String,
    /// Where it is mounted from, with procfs's octal escapes decoded.
    source: String,
}

/// Where the filesystem holding a directory is mounted from, when it is a
/// network share: a URL such as `smb://nas.local/photos`. `mounts` is
/// `/proc/self/mountinfo`, `fdinfo` the directory's `/proc/self/fdinfo`
/// entry and `path` where its descriptor resolves. `None` for local
/// filesystems and for what procfs does not say.
pub(super) fn mounted_from(mounts: &str, fdinfo: &str, path: Option<&Path>) -> Option<String> {
    let mount = find_mount(mounts, mount_id(fdinfo)?)?;
    if mount.kind != GVFS {
        return network(&mount.kind).then(|| network_url(&mount.kind, &mount.source));
    }
    // GVFS names each place by its mount spec in a folder below its mount
    // point; a pair root may sit deeper inside that place.
    let below = path?.strip_prefix(Path::new(&mount.point)).ok()?;
    let name = below.components().next()?.as_os_str().to_str()?;
    gvfs_url(name)
}

/// A filesystem type without FUSE's `fuse.` prefix.
fn filesystem(kind: &str) -> &str {
    kind.strip_prefix("fuse.").unwrap_or(kind)
}

/// Whether `kind` is a network filesystem.
fn network(kind: &str) -> bool {
    NETWORK_TYPES.binary_search(&filesystem(kind)).is_ok()
}

/// The URL a network filesystem is mounted from, in the forms macOS
/// reports: `smb://server/share` and `nfs://server/export`. Others keep
/// their type as the scheme.
fn network_url(kind: &str, source: &str) -> String {
    match filesystem(kind) {
        "cifs" | "smb3" | "smbfs" => format!("smb:{source}"),
        "nfs" | "nfs4" => {
            super::source_url("nfs", source).unwrap_or_else(|| format!("nfs://{source}"))
        }
        other => format!("{other}://{source}"),
    }
}

/// The URI of a GVFS place named by its mount spec, such as
/// `smb-share:server=nas,share=photos`, for the kinds that read another
/// computer's folders. Other places, such as a phone over MTP or an
/// archive, are not network shares.
fn gvfs_url(name: &str) -> Option<String> {
    let (kind, spec) = name.split_once(':')?;
    let items: Vec<(&str, String)> = spec
        .split(',')
        .filter_map(|item| {
            item.split_once('=')
                .map(|(key, value)| (key, unescape(value)))
        })
        .collect();
    let value = |key: &str| {
        items
            .iter()
            .find_map(|(k, v)| (*k == key).then_some(v.as_str()))
    };
    let user = value("user")
        .map(|user| format!("{user}@"))
        .unwrap_or_default();
    let port = value("port")
        .map(|port| format!(":{port}"))
        .unwrap_or_default();

    let url = match kind {
        "smb-share" => format!("smb://{user}{}{port}/{}", value("server")?, value("share")?),
        "sftp" => format!("sftp://{user}{}{port}/", value("host")?),
        "dav" | "dav+sd" | "davs" | "davs+sd" => {
            let scheme = if value("ssl") == Some("true") || kind.starts_with("davs") {
                "davs"
            } else {
                "dav"
            };
            format!(
                "{scheme}://{}{port}{}",
                value("host")?,
                value("prefix").unwrap_or("/")
            )
        }
        "ftp" | "ftps" | "ftpis" => format!("{kind}://{user}{}{port}/", value("host")?),
        "afp-volume" => format!("afp://{user}{}/{}", value("host")?, value("volume")?),
        _ => return None,
    };
    Some(url)
}

/// The mount with `id`, the first field of its line.
fn find_mount(mounts: &str, id: &str) -> Option<Mount> {
    let line = mounts
        .lines()
        .find(|line| line.split_whitespace().next() == Some(id))?;
    parse_mount(line)
}

/// procfs writes `mnt_id: 41` on its own line of a descriptor's info.
fn mount_id(fdinfo: &str) -> Option<&str> {
    fdinfo
        .lines()
        .find_map(|line| line.trim_start().strip_prefix("mnt_id:"))
        .map(str::trim)
}

/// The fields of one line: five fixed ones, mount options, optional
/// fields such as `shared:1` up to `-`, then type and source.
fn parse_mount(line: &str) -> Option<Mount> {
    let mut fields = line.split_whitespace();
    // ID, parent ID, major:minor, root within the filesystem.
    for _ in 0..4 {
        fields.next()?;
    }
    let point = unescape_octal(fields.next()?);
    for field in fields.by_ref() {
        if field == "-" {
            break;
        }
    }
    Some(Mount {
        point,
        kind: fields.next()?.to_owned(),
        source: unescape_octal(fields.next()?),
    })
}

/// procfs escapes a space, tab, newline or backslash in a path as three
/// octal digits: `/my\040disk`. Anything else follows literally.
fn unescape_octal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let escaped = rest
            .get(at + 1..at + 4)
            .and_then(|digits| u8::from_str_radix(digits, 8).ok())
            .filter(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\\'));
        match escaped {
            Some(byte) => {
                out.push(byte as char);
                rest = &rest[at + 4..];
            }
            None => {
                out.push('\\');
                rest = &rest[at + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// GVFS escapes a mount spec value as a URI component, so a share named
/// `My Photos` reads `share=My%20Photos`.
fn unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let hex = bytes.get(index + 1..index + 3);
        if bytes[index] == b'%'
            && let Some(byte) = hex
                .and_then(|hex| std::str::from_utf8(hex).ok())
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(byte);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Where `directory`'s filesystem is mounted from when it is a network
/// share; `None` wherever procfs does not answer.
#[cfg(target_os = "linux")]
pub(super) fn network_source(directory: &impl AsFd) -> Option<String> {
    let fd = directory.as_fd().as_raw_fd();
    let fdinfo = std::fs::read_to_string(format!("/proc/self/fdinfo/{fd}")).ok()?;
    let mounts = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
    // The resolved path. One replaced since the directory was opened ends
    // in " (deleted)" and names no place.
    let path = std::fs::read_link(format!("/proc/self/fd/{fd}")).ok();
    mounted_from(&mounts, &fdinfo, path.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GVFS_MOUNT: &str = "41 40 0:56 / /run/user/1000/gvfs rw,nosuid,nodev,relatime shared:22 master:5 - fuse.gvfsd-fuse gvfsd-fuse rw,user_id=1000\n";
    const LOCAL_MOUNT: &str = "30 1 8:1 / / ext4 rw,errors=remount-ro - ext4 /dev/sda1 rw\n";

    fn mount(id: &str, kind: &str, source: &str) -> String {
        format!("{id} 1 0:1 / /mnt/share rw,noatime - {kind} {source} rw\n")
    }

    fn fdinfo(id: &str) -> String {
        format!("pos:\t0\nflags:\t02100000\nmnt_id:\t{id}\nino:\t14641\n")
    }

    fn share(mounts: &str, id: &str, path: &str) -> Option<String> {
        mounted_from(mounts, &fdinfo(id), Some(Path::new(path)))
    }

    #[test]
    fn network_filesystems_are_sorted_for_the_search() {
        let mut sorted = NETWORK_TYPES;
        sorted.sort_unstable();
        assert_eq!(sorted, NETWORK_TYPES);
    }

    #[test]
    fn kernel_network_filesystems_report_their_source() {
        for (kind, source, url) in [
            ("cifs", "//nas.local/photos", "smb://nas.local/photos"),
            ("smb3", "//alice@nas/photos", "smb://alice@nas/photos"),
            (
                "nfs",
                "nas.local:/export/media",
                "nfs://nas.local/export/media",
            ),
            ("nfs4", "nas.local:/", "nfs://nas.local/"),
            (
                "sshfs",
                "alice@nas.local:/srv",
                "sshfs://alice@nas.local:/srv",
            ),
            (
                "fuse.sshfs",
                "alice@nas.local:/srv",
                "sshfs://alice@nas.local:/srv",
            ),
            (
                "9p",
                "trans=virtio,version=9p2000.L",
                "9p://trans=virtio,version=9p2000.L",
            ),
            ("glusterfs", "nas:/volume", "glusterfs://nas:/volume"),
            ("fuse.rclone", "remote:bucket", "rclone://remote:bucket"),
        ] {
            let mounts = format!("{LOCAL_MOUNT}{}", mount("52", kind, source));
            assert_eq!(
                share(&mounts, "52", "/mnt/share/deeper"),
                Some(url.to_owned()),
                "{kind}"
            );
            assert_eq!(share(&mounts, "52", "/mnt/share"), Some(url.to_owned()));
        }
    }

    #[test]
    fn local_and_unlisted_filesystems_report_nothing() {
        for kind in [
            "ext4",
            "btrfs",
            "xfs",
            "tmpfs",
            "overlay",
            "vfat",
            "exfat",
            "ntfs3",
            "zfs",
            "f2fs",
            "fuse.zfs",
            "fuse-overlayfs",
            "fuse",
            "ecryptfs",
            "virtiofs",
            "devtmpfs",
        ] {
            let mounts = format!("{LOCAL_MOUNT}{}", mount("52", kind, "/dev/loop0"));
            assert_eq!(share(&mounts, "52", "/mnt/share"), None, "{kind}");
        }
        assert_eq!(share(LOCAL_MOUNT, "30", "/home/alice"), None);
    }

    #[test]
    fn gvfs_places_name_the_network_place_they_hold() {
        let place = |name: &str, below: &str| {
            share(
                GVFS_MOUNT,
                "41",
                &format!("/run/user/1000/gvfs/{name}{below}"),
            )
        };
        assert_eq!(
            place("smb-share:server=nas.local,share=photos", "/2026"),
            Some("smb://nas.local/photos".into())
        );
        assert_eq!(
            place("smb-share:server=nas.local,share=photos", ""),
            Some("smb://nas.local/photos".into())
        );
        assert_eq!(
            place(
                "smb-share:share=My%20Photos%2C2014,user=alice,domain=WORK,server=192.168.1.5",
                ""
            ),
            Some("smb://alice@192.168.1.5/My Photos,2014".into())
        );
        assert_eq!(
            place("sftp:host=nas.local,user=alice", "/srv"),
            Some("sftp://alice@nas.local/".into())
        );
        assert_eq!(
            place("sftp:host=[fe80::1],port=2222", ""),
            Some("sftp://[fe80::1]:2222/".into())
        );
        assert_eq!(
            place("dav:host=dav.example.com,ssl=true", "/docs"),
            Some("davs://dav.example.com/".into())
        );
        assert_eq!(
            place(
                "dav:host=dav.example.com,port=8080,ssl=false,prefix=%2Fdav",
                "/docs"
            ),
            Some("dav://dav.example.com:8080/dav".into())
        );
        assert_eq!(
            place("davs+sd:host=_webdavs._tcp.example.com", ""),
            Some("davs://_webdavs._tcp.example.com/".into())
        );
        assert_eq!(
            place("ftp:host=example.com,user=anonymous", "/pub"),
            Some("ftp://anonymous@example.com/".into())
        );
        assert_eq!(
            place("afp-volume:host=nas.local,volume=Photos", ""),
            Some("afp://nas.local/Photos".into())
        );
    }

    #[test]
    fn gvfs_places_that_are_not_another_computer_report_nothing() {
        let place = |name: &str| share(GVFS_MOUNT, "41", &format!("/run/user/1000/gvfs/{name}"));
        for name in [
            "mtp:host=SAMSUNG_Model",
            "gphoto2:host=Camera",
            "archive:host=file.zip",
            "computer:",
            "network:",
            "trash:",
            "recent:",
            "http:host=example.com",
        ] {
            assert_eq!(place(name), None, "{name}");
        }
        // The mount itself only holds the places.
        assert_eq!(share(GVFS_MOUNT, "41", "/run/user/1000/gvfs"), None);
        // A folder outside the mount point, and one the descriptor no
        // longer resolves to, say nothing.
        assert_eq!(
            share(
                GVFS_MOUNT,
                "41",
                "/run/user/1000/gvfs-other/smb-share:server=nas,share=x"
            ),
            None
        );
        assert_eq!(mounted_from(GVFS_MOUNT, &fdinfo("41"), None), None);
    }

    #[test]
    fn optional_fields_and_escaped_paths_parse() {
        let line = "36 35 98:0 /mnt1 /my\\040disk rw,noatime shared:1 master:2 - nfs nas.local:/my\\011export rw,vers=4.2";
        assert_eq!(
            parse_mount(line),
            Some(Mount {
                point: "/my disk".into(),
                kind: "nfs".into(),
                source: "nas.local:/my\texport".into(),
            })
        );
        assert_eq!(unescape_octal("/a\\134b\\040c\\012d"), "/a\\b c\nd");
        // Not one of procfs's four escapes: the backslash is literal.
        assert_eq!(unescape_octal("/a\\101b"), "/a\\101b");
        assert_eq!(unescape_octal("/a\\4b"), "/a\\4b");
        assert_eq!(unescape("My%20Photos%2C2014"), "My Photos,2014");
        assert_eq!(unescape("100%"), "100%");
        assert_eq!(unescape("caf%C3%A9"), "café");
    }

    #[test]
    fn what_procfs_does_not_say_is_unknown() {
        assert_eq!(find_mount(LOCAL_MOUNT, "99"), None);
        assert_eq!(find_mount("", "30"), None);
        assert_eq!(mount_id("pos:\t0\nflags:\t0\n"), None);
        assert_eq!(mount_id("pos:\t0\nmnt_id:\t30\nino:\t1\n"), Some("30"));
        assert_eq!(mounted_from(LOCAL_MOUNT, &fdinfo("30"), None), None);
        // A line that ends before its type names no filesystem.
        assert_eq!(find_mount("30 1 8:1 / ext4 rw", "30"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_held_directory_names_its_own_mount_on_linux() {
        let temporary = tempfile::tempdir().unwrap();
        let root = crate::Root::open(temporary.path()).unwrap();
        let fd = root.directory.as_fd().as_raw_fd();
        let fdinfo = std::fs::read_to_string(format!("/proc/self/fdinfo/{fd}")).unwrap();
        let id = mount_id(&fdinfo).expect("procfs reports the mount ID");
        let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
        let mount = find_mount(&mounts, id).expect("the mount is in the table");
        assert!(!network(&mount.kind), "{}", mount.kind);
        let path = std::fs::read_link(format!("/proc/self/fd/{fd}")).unwrap();
        assert!(path.starts_with(&mount.point));
        // A local folder is no share, read through the descriptor itself.
        assert_eq!(root.network_source().unwrap(), None);
    }
}
