#!/opt/sekimore/libexec/busybox sh
# The certificate hook, run by init at each start: what is in /opt/sekimore/etc/ca (*.crt, PEM) becomes
# trusted in the container, in the way its Linux has for it, and what was taken out there no more.
P=/opt/sekimore
bb=$P/libexec/busybox
bundle=/etc/ssl/certs/ca-certificates.crt
r=0

$bb mkdir -p /run/sekimore
certs=$($bb ls $P/etc/ca/*.crt 2>/dev/null)
if [ -d /etc/pki/ca-trust/source/anchors ]; then to=/etc/pki/ca-trust/source/anchors update=update-ca-trust
else to=/usr/local/share/ca-certificates update=update-ca-certificates; fi
old=$($bb ls $to/sekimore-*.crt 2>/dev/null)
if [ -n "$certs$old" ]; then
  [ -z "$old" ] || $bb rm -f $old
  if command -v $update >/dev/null; then
    $bb mkdir -p $to
    for c in $certs; do $bb cp "$c" "$to/sekimore-${c##*/}"; done
    $update >/dev/null 2>&1 || { echo "ca.sh: $update failed" >&2; r=1; }
  elif [ -n "$certs" ]; then
    echo "ca.sh: no $update in this image: only docker trusts the certificates" >&2; r=1
  fi
fi
# for dockerd: the image's authorities, or Debian's when it has none, and ours
[ -s $bundle ] || bundle=$P/etc/ca-certificates.crt
$bb cat $bundle $certs > /run/sekimore/ca.crt
exit $r
