drive=$1 local=$2; src="$local/Downloads"; mkdir "$src"
openssl rand 200000000 > "$local/r"
for i in 1 2 3 4 5 6 7 8 9 10; do cat "$local/r"; done > "$src/a-big.pkg"
cat "$src/a-big.pkg" "$src/a-big.pkg" > "$src/m-big.npu"
cp "$src/a-big.pkg" "$src/z-big.zip"
for i in $(seq 40); do head -c $((i*1500000)) "$local/r" > "$src/med $i.pdf"; done
for i in $(seq 350); do head -c $((i*700)) "$local/r" > "$src/small $i.opus"; done
du -sh "$src"; date +%T
osascript <<A
with timeout of 280 seconds
tell application "Finder" to duplicate (POSIX file "$src" as alias) to (POSIX file "$drive" as alias)
end timeout
A
echo "osascript rc $?"; date +%T
( diff -r "$src" "$drive/Downloads" && echo SAME ) & p=$!; for i in $(seq 90); do kill -0 $p 2>/dev/null || break; sleep 1; done
date +%T; exit 1
