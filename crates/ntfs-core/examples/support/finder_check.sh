drive=$1 local=$2
mkdir "$local/src"; df -h "$local" | tail -1
openssl rand 200000000 > "$local/r"
for i in 1 2 3 4 5 6 7 8 9 10; do cat "$local/r"; done > "$local/src/a-big.pkg"
cp "$local/src/a-big.pkg" "$local/src/m-big.npu"; cat "$local/src/a-big.pkg" >> "$local/src/m-big.npu"
cp "$local/src/a-big.pkg" "$local/src/z-big.zip"
for i in $(seq 40); do head -c $((i*1500000)) "$local/r" > "$local/src/med $i.pdf"; done
for i in $(seq 350); do head -c $((i*700)) "$local/r" > "$local/src/small $i.opus"; done
xattr -w com.apple.metadata:kMDItemWhereFroms "oi" "$local/src/"*
du -sh "$local/src"
( for i in $(seq 60); do sleep 5; echo "$(date +%T) $(du -sm "$drive" 2>/dev/null | cut -f1) MB, mounted: $(mount | grep -c nfs)"; done ) & P=$!
date +%T
osascript <<A
with timeout of 280 seconds
tell application "Finder" to duplicate (every item of folder (POSIX file "$local/src" as alias)) to (POSIX file "$drive" as alias)
end timeout
A
echo "osascript rc $?"; date +%T; kill $P
diff -rq "$local/src" "$drive" | head
log show --last 6m --predicate 'process == "kernel" AND eventMessage CONTAINS[c] "nfs"' --style compact 2>/dev/null | tail -15
exit 1
