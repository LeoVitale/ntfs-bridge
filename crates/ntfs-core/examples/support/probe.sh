exec 2>&1
d=$1; cd "$d"; l=$2
x() { echo "XATTR $1"; xattr -w com.example.nota ola "$1"; echo "= $?"; sleep 0.3; }
mkdir F; echo 1 > F/1; echo 1 > F/2; ls -l@ F >/dev/null; sleep 1; x F/1; ls -la F; x F/1; x F/2; x F/1; ls -la F
rm F/1; echo 2 > F/1; x F/1
