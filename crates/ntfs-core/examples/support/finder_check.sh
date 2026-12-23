#!/bin/bash
# Uses a mounted drive the way a Mac does. Arguments: the mounted folder and a
# scratch folder on the Mac's own disk.
set -euo pipefail
drive=$1 local=$2
failed=0
# Runs one step from standard input and goes on after a failure, so that one
# run tells everything. In the background because `set -e` is off inside `||`.
step() {
  echo "--- $1"
  local start=$SECONDS body
  body=$(cat)
  ( set -euo pipefail; eval "$body" ) &
  wait $! || { echo "FAILED: $1"; failed=1; }
  echo "    $((SECONDS - start)) s"
}
script() { osascript -e 'with timeout of 60 seconds' -e "$1" -e 'end timeout'; }

step "It is a disk of its own, with real numbers, and we are not root" <<'STEP'
[ "$(id -u)" != 0 ]
mount | grep -F "$(basename "$drive"):/ on $drive (" # the name in the sidebar
df -h "$drive"
ls -la "$drive"
STEP

step "Copy a tree with Terminal tools, and compare" <<'STEP'
mkdir -p "$local/tree/Relatórios 2026/ação" "$local/tree/muitos"
touch "$local/tree/Relatórios 2026/ação/vazio.bin"
for size in 1 700 4096 65537 1048577 9000001; do
  openssl rand "$size" > "$local/tree/Relatórios 2026/ação/$size.bin"
done
for i in $(seq 200); do echo "n $i" > "$local/tree/muitos/arquivo $i.txt"; done
cp -Rp "$local/tree" "$drive/cp"
diff -r "$local/tree" "$drive/cp"
[ "$(stat -f %m "$local/tree/muitos/arquivo 7.txt")" = "$(stat -f %m "$drive/cp/muitos/arquivo 7.txt")" ]
STEP

step "Finder copies, renames and deletes" <<'STEP'
mkdir "$drive/Finder"
script "tell application \"Finder\" to duplicate (POSIX file \"$local/tree\" as alias) to (POSIX file \"$drive/Finder\" as alias)"
diff -r "$local/tree" "$drive/Finder/tree"
script "tell application \"Finder\" to set name of (POSIX file \"$drive/Finder/tree/muitos\" as alias) to \"poucos\""
[ -d "$drive/Finder/tree/poucos" ]
script "tell application \"Finder\" to make new folder at (POSIX file \"$drive/Finder\" as alias) with properties {name:\"Nova\"}"
script "tell application \"Finder\" to duplicate (POSIX file \"$drive/Finder/tree/poucos/arquivo 9.txt\" as alias) to (POSIX file \"$drive/Finder/Nova\" as alias)"
[ "$(cat "$drive/Finder/Nova/arquivo 9.txt")" = "n 9" ]
script "tell application \"Finder\" to delete (POSIX file \"$drive/Finder/Nova\" as alias)" || true
ls -la "$drive/Finder"
STEP

step "Tags and other extended attributes" <<'STEP'
ls -l@ "$drive/cp/muitos" >/dev/null # remembers that there are none
xattr -w com.example.nota "olá" "$drive/cp/muitos/arquivo 1.txt"
[ "$(xattr -p com.example.nota "$drive/cp/muitos/arquivo 1.txt")" = "olá" ]
STEP

step "Programs that edit in place: SQLite, git, memory mapping, random edits" <<'STEP'
sqlite3 "$drive/teste.db" "create table t(x); begin; with recursive c(n) as (select 1 union all select n+1 from c where n<20000) insert into t select n from c; commit; delete from t where x%3=0; vacuum;"
[ "$(sqlite3 "$drive/teste.db" 'pragma integrity_check; select count(*) from t' | xargs)" = "ok 13334" ]
git init -q "$drive/repo"
(cd "$drive/repo" && cp -R "$local/tree/muitos" . && git add . && git -c user.name=t -c user.email=t@example.com commit -qm um && git fsck --strict && [ -z "$(git status --porcelain)" ])
python3 - "$drive/random.bin" "$local/random.bin" <<'PY'
import mmap, os, random, sys
random.seed(7)
files = [open(p, "w+b") for p in sys.argv[1:]]
for step in range(1500):
    at, n, op = random.randrange(3_000_000), random.choice([1, 500, 9000, 200_000]), random.random()
    data = random.randbytes(n)
    for f in files:
        if op < 0.1: f.truncate(at)
        elif op < 0.15: os.fsync(f.fileno())
        elif op < 0.25 and os.fstat(f.fileno()).st_size > at + n:
            with mmap.mmap(f.fileno(), 0) as m: m[at:at + n] = data; m.flush()
        else: os.pwrite(f.fileno(), data, at)
    if step % 100 == 0:
        a, b = (os.pread(f.fileno(), 9_000_000, 0) for f in files)
        assert a == b, step
for f in files: f.close()
a, b = (open(p, "rb").read() for p in sys.argv[1:])
assert a == b
PY
STEP

step "Save by replacing, with awkward names" <<'STEP'
echo antigo > "$drive/nota 12:30?.txt"
echo novo > "$drive/.nota.tmp"
mv -f "$drive/.nota.tmp" "$drive/nota 12:30?.txt"
[ "$(cat "$drive/nota 12:30?.txt")" = novo ]
mv "$drive/teste.db" "$drive/Teste.db"
ls "$drive" | grep -qx Teste.db
STEP

step "Several copies at once, then delete everything" <<'STEP'
for i in 1 2 3 4; do cp -R "$local/tree" "$drive/p$i" & done
wait
for i in 1 2 3 4; do diff -r "$local/tree" "$drive/p$i"; done
rm -rf "$drive"/p?
[ -z "$(ls -d "$drive"/p? 2>/dev/null)" ]
STEP

step "Speed" <<'STEP'
dd if=/dev/zero of="$drive/grande.bin" bs=1m count=50 2>&1 | tail -1
rm "$drive/grande.bin"
STEP

step "What Finder shows" <<'STEP'
open "$drive"
script 'tell application "Finder" to set bounds of front window to {60, 40, 960, 700}' || true
sleep 4
script 'tell application "Finder" to get name of every disk' || true
if screencapture -x "$local/shot.png"; then
  sips -Z 1100 -s format jpeg -s formatOptions 45 "$local/shot.png" --out "$local/shot.jpg" >/dev/null
  echo "SCREENSHOT-BEGIN"; base64 -i "$local/shot.jpg" | fold -w 200; echo "SCREENSHOT-END"
fi
STEP

exit $failed
