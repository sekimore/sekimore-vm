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
r=0 nl='
'

$bb mkdir -p $run
# one at a time (this busybox has no flock). The lock names who holds it, and one that was killed holds
# nothing: whoever has ca.take may remove it then, so nobody removes the lock of the next. Who holds it
# for long keeps only this container waiting, and not for ever
lock=$run/ca.lock n=0
until $bb ln -s $$ $lock 2>/dev/null; do
  if $bb mkdir $run/ca.take 2>/dev/null; then
    [ -d "/proc/$($bb readlink $lock || echo none)" ] || $bb rm -rf $lock
    $bb rmdir $run/ca.take
  fi
  n=$((n + 1)); [ $n -lt 60 ] || break
  $bb usleep 500000
done
trap '[ "$($bb readlink $lock)" != $$ ] || $bb rm -f $lock' EXIT
[ -s $cert ] || cert=''
if command -v update-ca-trust >/dev/null; then
  to=/etc/pki/ca-trust/source/anchors update=update-ca-trust bundle=/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem
elif command -v update-ca-certificates >/dev/null; then to=/usr/local/share/ca-certificates update=update-ca-certificates
else to='' update=''; fi

# each certificate of a file as one line
lines() { $bb awk '/-BEGIN /{ b = ""; i = 1; next } /-END /{ if (i) print b; i = 0 } i { sub(/\r$/, ""); b = b $0 }' "$@" 2>/dev/null; }
# ours that may be in the bundle, by line, and "busy" until all is done. On the disk of the bundle: a run
# that failed or was killed is known to the next, whatever it left
state=/var/lib/sekimore/ca
keep() { $bb mkdir -p ${state%/*} && { $bb printf '%s\n' "$1" > $state.new && $bb mv $state.new $state; } 2>/dev/null || { $bb rm -f $state.new; return 1; }; }
want='' ours=''
if [ -n "$cert" ]; then
  want=$(lines $cert)
  [ -n "$want" ] || { echo "ca.sh: $cert is no certificate" >&2; exit 1; }
  # named by content: update-ca-certificates does not see a new certificate under an old name
  [ -z "$to" ] || ours=$to/sekimore-gw-$($bb md5sum $cert | $bb cut -c1-8).crt
fi
# a pipe or a folder there would hold this up: whoever put it there, the record is lost
if [ -e $state ] && [ ! -f $state ]; then $bb rm -rf $state; was=busy; else was=$($bb cat $state 2>/dev/null); fi
# only names as ours are: somebody may have a sekimore-gw-mine.crt
x='[0-9a-f]'
others() { for f in $to/sekimore-gw-$x$x$x$x$x$x$x$x.crt; do [ ! -e "$f" ] || [ "$f" = "$ours" ] || echo "$f"; done; }
# what is wrong with the bundle, by looking at it: only that says who is trusted
wrong() {
  # never empty: this grep takes an empty list of patterns for one that fits everything
  { echo none; lines $bundle; } > $run/ca.has
  [ -z "$want" ] || [ -z "$(echo "$want" | $bb grep -vxFf $run/ca.has)" ] || echo "the gateway's certificate is not in $bundle"
  old=$(printf '%s\n' "$was" | $bb grep -vxF "${want:-busy}" | $bb grep . | $bb grep -xFf $run/ca.has)
  [ -n "$old" ] || return 0
  # who still gives it, if it is a file of the folder: a copy that somebody made
  from=''
  [ -z "$to" ] || from=$($bb find $to -type f | while read -r f; do [ -z "$(lines "$f" | $bb grep -xF "$old")" ] || echo "$f"; done)
  echo "a certificate of before is still in $bundle${from:+, from }"$from
}
todo=1
if [ "$was" = "$want" ] && [ -z "$(wrong)" ]; then
  if [ -n "$to" ]; then [ -n "$(others)" ] || todo=''
  elif [ -n "$want" ] || ! $bb grep -qs '^# sekimore: begin' $bundle; then todo=''; fi
fi
if [ -n "$todo" ]; then
  # an update that did not end has to begin from nothing: it does not make up for the links it left out
  fresh=''
  case $was in *busy*) [ "$update" != update-ca-certificates ] || fresh=--fresh ;; esac
  case $was in *"$want"*) all=$was ;; *) all=$was$nl$want ;; esac
  # no room for that: a new one is not begun. One that has to go is known already
  keep "$(printf '%s\nbusy\n' "$all" | $bb grep . | $bb sort -u)" || [ -z "$want" ] || { echo "ca.sh: $state cannot be written" >&2; exit 1; }
  if [ -n "$update" ]; then
    others | while read -r f; do $bb rm -f "$f"; done
    [ -z "$cert" ] || { $bb mkdir -p $to && $bb cp $cert $ours; } || r=1
    # what a killed update left there, Debian's next one would add to
    $bb rm -f $bundle.new
    # shellcheck disable=SC2086 # nothing when it is not needed
    $update $fresh >/dev/null 2>&1 || { echo "ca.sh: $update failed" >&2; r=1; }
  else
    new=$run/bundle
    $bb sed '/^# sekimore: begin/,/^# sekimore: end/d' $bundle 2>/dev/null > $new
    if [ -n "$cert" ]; then
      # where the image has no authorities at all: Debian's too, or the file would hold ours alone
      { [ -s $new ] && own=1 || own=''; echo '# sekimore: begin'; [ -n "$own" ] || $bb cat $P/etc/ca-certificates.crt
        $bb cat $cert; echo; echo '# sekimore: end'; } > $new.part
      $bb cat $new.part >> $new
    fi
    # beside it and then in its place: a full disk must not leave half of the image's own
    at=$($bb readlink -f $bundle || echo $bundle)
    if [ ! -s $new ]; then $bb rm -f $bundle
    elif ! { $bb mkdir -p ${at%/*} && $bb cat $new > $at.new && $bb chmod 0644 $at.new && $bb mv $at.new $at; } 2>/dev/null; then
      $bb rm -f $at.new; echo "ca.sh: $at cannot be written" >&2; r=1
    fi
    $bb rm -f $new $new.part
  fi
  no=$(wrong)
  [ -z "$no" ] || { echo "ca.sh: $no" >&2; r=1; }
  # when this is not written the next run does it all once more
  [ $r != 0 ] || if [ -n "$want" ]; then keep "$want"; else $bb rm -f $state; fi
fi
$bb rm -f $run/ca.has
# for dockerd: the image's authorities, or Debian's when it has none, and ours
[ -s $bundle ] || bundle=$P/etc/ca-certificates.crt
# shellcheck disable=SC2086 # nothing when there is none
$bb cat $bundle $cert > $run/ca.new && $bb mv $run/ca.new $run/ca.crt || r=1
exit $r
