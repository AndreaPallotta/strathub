FROM ubuntu:24.04

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libgcc-s1 python3 \
    && rm -rf /var/lib/apt/lists/*

COPY paper_service_smoke.py /usr/local/bin/paper_service_smoke.py

WORKDIR /opt/paper
