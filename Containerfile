FROM registry.access.redhat.com/ubi10/ubi-micro:latest AS runtime

LABEL org.opencontainers.image.title="pntosd" \
      org.opencontainers.image.description="pntOS runtime." \
      org.opencontainers.image.licenses="MPL-2.0" \
      org.opencontainers.image.source="https://github.com/rust-pnt/pntos"

COPY target/release/pntosd /usr/local/bin/pntosd

RUN mkdir -p /usr/lib/pntos /var/lib/pntos \
    && chown 1001:1001 /var/lib/pntos

VOLUME ["/var/lib/pntos"]

USER 1001:1001
WORKDIR /var/lib/pntos

ENTRYPOINT ["/usr/local/bin/pntosd"]
CMD ["--check", "/etc/pntos/system.ini"]
