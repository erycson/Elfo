# A real NFS server (nfs-ganesha, in user space) and an MIT KDC, for tests/nfs_ganesha.rs.
FROM debian:bookworm-slim
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    nfs-ganesha nfs-ganesha-vfs nfs-common rpcbind netbase krb5-kdc krb5-admin-server krb5-user krb5-pkinit openssl \
    && rm -rf /var/lib/apt/lists/*
RUN useradd --uid 1000 --create-home alice
COPY start.sh /start.sh
ENTRYPOINT ["sh", "/start.sh"]
