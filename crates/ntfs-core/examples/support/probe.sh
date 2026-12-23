d=$1; cd "$d"; l=$2
t() { "$@" >/tmp/o 2>&1; r=$?; echo "$r  \$ $*  $(grep -o 'Errno.*' /tmp/o | cut -c1-40)"; }
x() { t xattr -w com.example.nota ola "$1"; }
mkdir -p "$l/s"; echo 1 > "$l/s/1"; ls -laOe "$l/s"; stat -f '%N %Sf %f %p' "$l/s" "$l/s/1"
cp -Rp "$l/s" A; ls -laOe A; stat -f '%N %Sf %f %p %u %g' A A/1; x A/1; echo n > A/new; x A/new; x A; sleep 1; x A/1; touch A/z; x A/1
mkdir B; cp -p "$l/s/1" B/1; x B/1
mkdir C; echo 1 > C/1; chmod 755 C; x C/1; echo 1 > C/2; chown $(id -u):$(id -g) C; x C/2; echo 1 > C/3; touch -r "$l/s" C; x C/3
mkdir D; echo 1 > D/1; chmod 644 D/1; x D/1; echo 1 > D/2; touch -r "$l/s/1" D/2; x D/2; echo 1 > D/3; chown $(id -u):$(id -g) D/3; x D/3; echo 1 > D/4; chflags 0 D/4; x D/4; 
mkdir E; echo 1 > E/1; chmod -N E/1; x E/1; chmod -N E; x E/1; echo 2 >E/2; chflags 0 E; x E/2
