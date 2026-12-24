# watch.sh <name> <seconds>: heartbeat to stdout and to a commit status
start=$(date +%s)
while :; do
  t=$(( $(date +%s) - start )); [ $t -gt $2 ] && break
  pid=$(pgrep -x disk_check | head -1)
  mem=$(vm_stat | awk '/Pages free/{f=$3}/Anonymous/{a=$3}/File-backed/{b=$3}/wired/{w=$4}/occupied by comp/{c=$5}END{printf "free%d anon%d file%d wired%d comp%d MB",f/64,a/64,b/64,w/64,c/64}')
  st=$(ps -o state=,rss=,time= -p "$pid" 2>/dev/null | xargs)
  last=$(tail -1 /tmp/out.txt | cut -c1-40)
  img=$(du -m /tmp/x/big.img | cut -f1)
  line="t=$t img=$img $mem ps=[$st] $last"
  echo "$line"
  ( gh api "repos/$GITHUB_REPOSITORY/statuses/$GITHUB_SHA" -f state=pending -f "context=$1" -f "description=$(echo "$line" | cut -c1-138)" >/dev/null 2>&1 & )
  netstat -an -p tcp | awk -v p="127.0.0.1.$(cat /tmp/port 2>/dev/null)" '$4==p||$5==p' | head -4
  if [ "$img" = "$old" ] && [ $img -gt 6700 ] && ! grep -q "osascript rc" /tmp/out.txt; then
    flat=$((flat + 1)); echo "FLAT $flat"
    if [ $flat = 2 ]; then sudo spindump -notarget 2 10 -file /tmp/spin.txt >/dev/null 2>&1; fi
  else flat=0; fi
  old=$img
  grep -q "panicked" /tmp/out.txt && break
  sleep 2
done
echo "=== out"; cat /tmp/out.txt; echo "=== log"; cat ~/Library/Logs/NTFS*.log | head -60
echo "=== spin"; [ -e /tmp/spin.txt ] && for p in kernel_task disk_check DesktopServicesHelper Finder diskimages-helper; do echo "##### $p"; awk -v p="$p" '/^Process: /{on=index($0,p)}on' /tmp/spin.txt | cut -c1-170 | grep -v "^ *$" | (if [ $p = kernel_task ]; then grep -B12 -A3 -i "nfs"; else cat; fi) | head -130; done
echo "=== kernel"; sudo dmesg | grep -i "nfs\|vm_page\|jetsam" | tail -20; mount | grep nfs
