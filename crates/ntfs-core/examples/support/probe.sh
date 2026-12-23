d=$1; cd "$d"; l=$2
t() { echo "\$ $*"; "$@" 2>&1; echo "  -> $?"; }
mkdir -p "$l/tree/muitos"; for i in 1 2 3 4 5 6 7 8; do echo "n $i" > "$l/tree/muitos/arquivo $i.txt"; done
ls -la@ "$l/tree/muitos" | head -4
cp -Rp "$l/tree" cp; ls -la@ cp/muitos | head -5
t xattr -w com.example.nota "olá" "$d/cp/muitos/arquivo 1.txt"
t xattr -w com.example.nota "ola" "$d/cp/muitos/arquivo 2.txt"
cp -R "$l/tree" cp2
t xattr -w com.example.nota "ola" "$d/cp2/muitos/arquivo 2.txt"
osascript -e "tell application \"Finder\" to duplicate (POSIX file \"$l/tree\" as alias) to (POSIX file \"$d\" as alias)"
t xattr -w com.example.nota "ola" "$d/cp2/muitos/arquivo 3.txt"
t xattr -w com.example.nota "ola" "$d/tree/muitos/arquivo 3.txt"
ls -la@ tree/muitos | head -8
