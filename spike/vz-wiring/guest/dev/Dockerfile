# dev: Debian with its own dockerd (DinD) and sshd. Built inside an app VM, so the base image
# and every package come through sekimore-gw.
FROM debian:trixie
RUN apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      docker.io docker-cli openssh-server iptables ca-certificates procps \
 && rm -rf /var/lib/apt/lists/* \
 && mkdir -p /run/sshd /root/.ssh
COPY authorized_keys /root/.ssh/authorized_keys
COPY entry.sh /usr/local/bin/dev-entry
RUN chmod 600 /root/.ssh/authorized_keys && chmod 755 /usr/local/bin/dev-entry
VOLUME /var/lib/docker
EXPOSE 22
ENTRYPOINT ["/usr/local/bin/dev-entry"]
