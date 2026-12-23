"""The actor's create-once receipt publication (crates/ingestion
journal_readback/files.rs create_once), step for step, in one directory of
the described file system: a 0400 temporary sibling written and synced, a
hard link under the final name with linkat(…, 0), a second link refused with
EEXIST, the temporary name removed and the directory synced (4-09 S13b, D-8).
Run by disk_check.sh as the slot's uid; exit 0 only if every step holds.
"""
from __future__ import annotations

import os
import sys

NAME = "receipt"
CONTENT = b"receipt of one readback round\n"


def main(directory: str) -> int:
    folder = os.open(directory, os.O_RDONLY | os.O_DIRECTORY)
    partial = f".{NAME}.partial.{os.getpid()}"
    fd = os.open(partial, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC, 0o400, dir_fd=folder)
    os.write(fd, CONTENT)
    os.fsync(fd)
    os.close(fd)
    # follow_symlinks=False: linkat without AT_SYMLINK_FOLLOW, as AtFlags::empty().
    os.link(partial, NAME, src_dir_fd=folder, dst_dir_fd=folder, follow_symlinks=False)
    if os.stat(NAME, dir_fd=folder).st_nlink != 2:
        print("linkat: the published name is not a second link", file=sys.stderr)
        return 1
    try:
        os.link(partial, NAME, src_dir_fd=folder, dst_dir_fd=folder, follow_symlinks=False)
    except FileExistsError:
        pass
    else:
        print("linkat replaced an existing receipt", file=sys.stderr)
        return 1
    os.unlink(partial, dir_fd=folder)
    os.fsync(folder)
    with open(os.open(NAME, os.O_RDONLY | os.O_NOFOLLOW, dir_fd=folder), "rb") as receipt:
        published = receipt.read()
    if published != CONTENT or os.stat(NAME, dir_fd=folder).st_nlink != 1:
        print("linkat: the receipt changed after publication", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
