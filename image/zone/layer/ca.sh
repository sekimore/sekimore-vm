#!/opt/sekimore/libexec/busybox sh
# The certificate hook: the certificate of this zone's gateway (gateway/ca.crt, PEM) becomes trusted in
# the container, instead of the one before; without the file, none of ours is. By the image's own
# command for it; an image without one gets a marked part at the end of the usual file.
# init runs it at each start; run it again when the file has come or changed, at any time. A dockerd
# that runs does not take a new one from this, only after a restart. What it reads at each pull is
# /etc/docker/certs.d/<registry>/ca.crt: the way for a gateway that ends TLS for registries; today's does not.
# Also for our own image, which has no layer but its own busybox: sh ca.sh
P=/opt/sekimore
bb=$P/libexec/busybox; [ -x $bb ] || bb=busybox
cert=$P/gateway/ca.crt
bundle=/etc/ssl/certs/ca-certificates.crt
run=/run/sekimore
r=0

$bb mkdir -p $run
# one at a time (this busybox has no flock). The lock names who holds it, and one that was killed holds
# nothing. Who holds it for long keeps only this container waiting, and not for ever
lock=$run/ca.lock n=0
until $bb ln -s $$ $lock 2>/dev/null; do
  if [ ! -d "/proc/$($bb readlink $lock || echo none)" ]; then $bb rm -rf $lock; else $bb sleep 1; fi
  n=$((n + 1)); [ $n -lt 30 ] || break
done
trap '[ "$($bb readlink $lock)" != $$ ] || $bb rm -f $lock' EXIT
[ -s $cert ] || cert=''
if command -v update-ca-trust >/dev/null; then to=/etc/pki/ca-trust/source/anchors update=update-ca-trust
elif command -v update-ca-certificates >/dev/null; then to=/usr/local/share/ca-certificates update=update-ca-certificates
else to='' update=''; fi
if [ -n "$update" ]; then
  # named by content: update-ca-certificates does not see a new certificate under an old name
  ours='' was=''
  [ -z "$cert" ] || ours=$to/sekimore-gw-$($bb md5sum $cert | $bb cut -c1-8).crt
  for f in $to/sekimore-gw*.crt; do if [ -e "$f" ] && [ "$f" != "$ours" ]; then was=1; $bb rm -f "$f" || r=1; fi; done
  if [ -n "$cert$was" ]; then
    [ -z "$cert" ] || { $bb mkdir -p $to && $bb cp $cert $ours; } || r=1
    $update >/dev/null 2>&1 || { echo "ca.sh: $update failed" >&2; r=1; }
  fi
elif [ -n "$cert" ] || $bb grep -qs '^# sekimore: begin' $bundle; then
  new=$run/bundle
  $bb sed '/^# sekimore: begin/,/^# sekimore: end/d' $bundle 2>/dev/null > $new
  if [ -n "$cert" ]; then
    # where the image has no authorities at all: Debian's too, or the file would hold ours alone
    { [ -s $new ] && own=1 || own=''; echo '# sekimore: begin'; [ -n "$own" ] || $bb cat $P/etc/ca-certificates.crt
      $bb cat $cert; echo; echo '# sekimore: end'; } > $new.part
    $bb cat $new.part >> $new
  fi
  if [ -s $new ]; then $bb mkdir -p ${bundle%/*} && $bb cat $new > $bundle || r=1; else $bb rm -f $bundle; fi
  $bb rm -f $new $new.part
fi
# for dockerd: the image's authorities, or Debian's when it has none, and ours
[ -s $bundle ] || bundle=$P/etc/ca-certificates.crt
# shellcheck disable=SC2086 # nothing when there is none
$bb cat $bundle $cert > $run/ca.new && $bb mv $run/ca.new $run/ca.crt || r=1
exit $r
