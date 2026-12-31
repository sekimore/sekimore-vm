modprobe vsock_loopback; rm -f /srv/work/*; chown 1000:1000 /srv/work
systemctl start sekivm-agent; sleep 2
T=$(ls /image/deps/folders-* | grep -v '\.d$' | head -1)
SVM_LAB=${FILES:-2000} RUST_BACKTRACE=1 "$T" --nocapture the_acceptance_rows 2>&1
systemctl list-units --all 'run-*' --no-pager | head
ls -la /srv/work /var/lib/sekivm-sync; du -sm /var/lib/sekivm-sync
journalctl -b --no-pager -o short-monotonic | grep -iE 'sekivm|sync-agent|oom|denied' | tail -40
