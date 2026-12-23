exec 2>&1
d=$1; cd "$d"; l=$2
nfsstat -m "$d" | grep -i "current\|flags\|general" -A3 | head -8
x() { xattr -w com.example.nota ola "$1" >/tmp/o 2>&1; echo "RESULT $? $1 $(cut -c1-40 /tmp/o)"; }
for n in F G; do mkdir $n; echo 1 > $n/1; echo 1 > $n/2; echo 1 > $n/3; ls -l@ $n >/dev/null; x $n/1; x $n/2; x $n/1; x $n/3; done
mkdir H; echo 1 > H/1; echo 1 > H/2; xattr H/1; x H/1; xattr H/2; xattr H/1; x H/2
mkdir I; echo 1 > I/1; echo 1 > I/2; xattr I/1; xattr I/2; ls I; x I/1; x I/2
mkdir J; echo 1 > J/1; echo 1 > J/2;  ls -l J; x J/1; x J/2; rm -rf F G H I J
exit 1
