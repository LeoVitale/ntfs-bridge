d=$1; cd "$d"; l=$2
t() { "$@" >/tmp/o 2>&1; r=$?; echo "$r  \$ $*  $(grep -o 'Errno.*' /tmp/o | cut -c1-40)"; }
x() { t xattr -w com.example.nota ola "$1"; }
mkdir F; echo 1 > F/1; echo 1 > F/2; ls -l@ F >/dev/null; x F/1; x F/1; sleep 2; x F/1; x F/2
mkdir -p "$l/s/m"; for i in 1 2 3 4 5 6 7 8; do echo $i > "$l/s/m/$i"; done
cp -Rp "$l/s" G; x G/m/1; x G/m/2; sleep 3; x G/m/1; sleep 5; x G/m/1; x G/m/3; ls -la@ G/m | head -20; echo x >> G/m/4; x G/m/4; mv G/m/5 G/m/55; x G/m/55; touch G/m/6; x G/m/6; t touch G/m/._7; ls -la G/m
mkdir G/m/novo; x G/m/novo; echo > G/m/novo.txt; x G/m/novo.txt; x G; x G/m
cp -Rp "$l/s/m" H; x H/1; x H/2
sudo log show --last 1m --predicate 'process == "kernel" AND (eventMessage CONTAINS "xattr" OR eventMessage CONTAINS "Sandbox" OR eventMessage CONTAINS "System Policy")' --style compact | tail -15 | cut -c1-220
