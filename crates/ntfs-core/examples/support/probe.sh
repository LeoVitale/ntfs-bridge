d=$1; cd "$d"
t() { echo "\$ $*"; "$@" 2>&1; echo "  -> $?"; }
echo x > a.txt
t xattr -w com.example.nota ola a.txt; ls -la@
t xattr -w com.example.nota ola a.txt
t xattr -p com.example.nota a.txt
mkdir pasta; t xattr -w com.example.nota ola pasta
echo y > "b c.txt"; t xattr -w user.x 1 "b c.txt"
echo y > l.txt; t xattr -w com.apple.metadata:_kMDItemUserTags '("Red\n6")' l.txt
echo z > /tmp/loc; xattr -w com.example.k v /tmp/loc; t cp -p /tmp/loc loc; t xattr -l loc
ls -la@; rm -v a.txt; ls -la; id
