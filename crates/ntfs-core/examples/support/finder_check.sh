exec 2>&1
d=$1; cd "$d"; l=$2
D() { touch /tmp/dump; sleep 0.2; mkdir q; ls -l@ q; touch q/a; cat q/a; rm -r q; rm -f /tmp/dump; }
T() { local a=$(python3 -c 'import time;print(time.time())'); "$@"; echo "TIME $(python3 -c "import time;print(round(time.time()-$a,2))") $*"; }
mkdir "$l/t"; for i in $(seq 300); do echo "n $i" > "$l/t/arquivo $i.txt"; done
D
T cp -R "$l/t" a; D
T cp -Rp "$l/t" b; D
T diff -r "$l/t" a; D
T rm -rf a; D
T osascript -e "tell application \"Finder\" to duplicate (POSIX file \"$l/t\" as alias) to (POSIX file \"$d\" as alias)"; D
exit 1
