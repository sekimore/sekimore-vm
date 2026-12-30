#!/opt/sekimore/libexec/busybox sh
# The certificate hook, run by init at each start: what is in /opt/sekimore/etc/ca (*.crt, PEM) becomes
# trusted in the container, and what was taken out there no more. By the image's own command for it;
# an image without one gets a marked part at the end of the usual file.
P=/opt/sekimore
bb=$P/libexec/busybox
bundle=/etc/ssl/certs/ca-certificates.crt
r=0

$bb mkdir -p /run/sekimore
certs=$($bb ls $P/etc/ca/*.crt 2>/dev/null)
if command -v update-ca-trust >/dev/null; then to=/etc/pki/ca-trust/source/anchors update=update-ca-trust
elif command -v update-ca-certificates >/dev/null; then to=/usr/local/share/ca-certificates update=update-ca-certificates
else to='' update=''; fi
if [ -n "$update" ]; then
  old=$($bb ls $to/sekimore-*.crt 2>/dev/null)
  if [ -n "$certs$old" ]; then
    # shellcheck disable=SC2086 # a list of files, whose names are ours
    [ -z "$old" ] || $bb rm -f $old
    $bb mkdir -p $to
    for c in $certs; do $bb cp "$c" "$to/sekimore-${c##*/}"; done
    $update >/dev/null 2>&1 || { echo "ca.sh: $update failed" >&2; r=1; }
  fi
elif [ -n "$certs" ] || $bb grep -qs '^# sekimore: begin' $bundle; then
  new=/run/sekimore/bundle
  $bb sed '/^# sekimore: begin/,/^# sekimore: end/d' $bundle 2>/dev/null > $new
  if [ -n "$certs" ]; then
    # where the image has no authorities at all: Debian's too, or the file would hold ours alone
    { [ -s $new ] && own=1 || own=''; echo '# sekimore: begin'; [ -n "$own" ] || $bb cat $P/etc/ca-certificates.crt
      # shellcheck disable=SC2086
      $bb cat $certs; echo '# sekimore: end'; } > $new.part
    $bb cat $new.part >> $new
  fi
  if [ -s $new ]; then $bb mkdir -p ${bundle%/*} && $bb cat $new > $bundle || r=1; else $bb rm -f $bundle; fi
  $bb rm -f $new $new.part
fi
# for dockerd: the image's authorities, or Debian's when it has none, and ours
[ -s $bundle ] || bundle=$P/etc/ca-certificates.crt
# shellcheck disable=SC2086
$bb cat $bundle $certs > /run/sekimore/ca.crt
exit $r
