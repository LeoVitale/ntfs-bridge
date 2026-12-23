drive=$1 local=$2
mount | grep nfs; df "$drive" | tail -1
time (echo oi > "$drive/x.txt"; cat "$drive/x.txt"; ls "$drive" | wc -l)
osascript -l JavaScript -e "ObjC.import('Foundation'); var u=\$.NSURL.fileURLWithPath('$drive'); ['NSURLVolumeURLForRemountingKey','NSURLVolumeLocalizedNameKey','NSURLVolumeNameKey','NSURLVolumeIsLocalKey','NSURLVolumeIsBrowsableKey'].map(function(k){var r=Ref(); u.getResourceValueForKeyError(r,k,null); return k+'='+(r[0]&&r[0].description?r[0].description.js:'nil')}).join('\n')"
osascript -e 'tell application "Finder"
close every window
open (POSIX file "'"$drive"'" as alias)
set bounds of front window to {0, 30, 620, 990}
make new Finder window to computer container
set bounds of front window to {630, 30, 1250, 700}
activate
get name of every disk
end tell'
sleep 5
screencapture -x "$local/shot.png"; sips -Z 1300 -s format jpeg -s formatOptions 50 "$local/shot.png" --out "$local/shot.jpg" >/dev/null
echo "SHOT-BEGIN"; base64 -i "$local/shot.jpg" | fold -w 200; echo "SHOT-END"
exit 1
