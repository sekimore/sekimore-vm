FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends curl ca-certificates dnsutils netcat-openbsd iproute2 iputils-ping && rm -rf /var/lib/apt/lists/*
