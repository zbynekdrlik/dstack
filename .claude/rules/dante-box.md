---
paths:
  - "tools/linux/dante-box/**"
  - "tools/linux/tests/dante_box_test.py"
  - "tools/linux/tests/dante-box.test.sh"
  - "scripts/pack-dante-box.sh"
---

# dante-box (dstack #741)

- **One question a step** (`problems`, read only); the check, the dry run and the read-back all ask it. A new value goes into `problems` and the act, never into a second list.
- **The proof that the readers are right is a box that is known good:** `check` on iemmixer's N100 (1.1.2027) named only our own file names as missing, no measured value. Run it there after a change of a reader: it only reads (`chrt -i 0 taskset -c 0`, from `/tmp`).
- It runs as `python3 -I -B <folder>` (`-B`: `__main__.py` is compiled before any line of it runs): no `__pycache__` may stay behind (root's files in a user's folder), and a relative `--settings` is the caller's, not `/`'s.
- The fake computer in the tests models systemd, dpkg, grub, tc and nft; what those really print is checked by `dante-box.test.sh` (CI, root). dev1 cannot run it (no root, no user namespaces).
