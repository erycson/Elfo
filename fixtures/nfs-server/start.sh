#!/bin/sh
# Runs again, keeping the server's state, when the container is restarted.
# GRACE: seconds of the grace period, in which clients take their locks back (none without it).
# SEC: the security flavors of the export. With krb5 among them, an MIT KDC of the realm
# ELFO.TEST runs here too and leaves the client's keys in /keys. ENCTYPE: the only enctype of the
# keys and of the tickets. PKINIT: `rsa` or `ec`, the kind of the client's key; the key in its
# keytab is then stale, so that only its certificate proves who it is. DH_MIN: the smallest
# Diffie-Hellman group the KDC takes.
set -e
SEC=${SEC:-sys}
if [ -n "$GRACE" ]; then
    grace="Graceless = false; Grace_Period = $GRACE;"
else
    grace="Graceless = true;"
fi
cat > /etc/ganesha/ganesha.conf <<END
NFS_CORE_PARAM {
    NFS_Port = 32049;
    MNT_Port = 32048;
    NLM_Port = 32047;
    Protocols = 3, 4;
    Enable_NLM = true;
    Enable_RQUOTA = false;
}
NFSv4 {
    $grace
    Lease_Lifetime = 20;
}
EXPORT {
    Export_Id = 1;
    Path = /export;
    Pseudo = /export;
    Access_Type = RW;
    Squash = No_Root_Squash;
    SecType = $SEC;
    Protocols = 3, 4;
    Transports = UDP, TCP;
    FSAL { Name = VFS; }
}
END
chmod 755 /export
# Ganesha reads the mount table, which not every engine links there.
[ -e /etc/mtab ] || ln -s /proc/self/mounts /etc/mtab
# statd looks the client's address up; without DNS that fails at once instead of timing out.
sed -i 's/^hosts:.*/hosts: files/' /etc/nsswitch.conf
case $SEC in
*krb5*)
    enctype=${ENCTYPE:-aes256-cts-hmac-sha1-96}
    cat > /etc/krb5.conf <<END
[libdefaults]
    default_realm = ELFO.TEST
    dns_lookup_kdc = false
    rdns = false
    permitted_enctypes = $enctype
[realms]
    ELFO.TEST = {
        kdc = 127.0.0.1
    }
END
    cat > /etc/krb5kdc/kdc.conf <<END
[realms]
    ELFO.TEST = {
        supported_enctypes = $enctype:normal
        max_life = ${MAX_LIFE:-10h}
    }
END
    if [ -n "$PKINIT" ]; then
        cat >> /etc/krb5kdc/kdc.conf <<END
[kdcdefaults]
    pkinit_identity = FILE:/etc/krb5kdc/kdc.pem,/etc/krb5kdc/kdckey.pem
    pkinit_anchors = FILE:/etc/krb5kdc/ca.pem
    pkinit_dh_min_bits = ${DH_MIN:-2048}
END
    fi
    if [ ! -e /keys/krb5cc_1000 ]; then
    kdb5_util create -s -r ELFO.TEST -P master >/dev/null
    mkdir -p /keys
    add() { kadmin.local -q "addprinc -randkey $2 $1" >/dev/null; }
    add nfs/nfs.elfo.test ""
    kadmin.local -q "ktadd -k /etc/krb5.keytab nfs/nfs.elfo.test" >/dev/null
    # The machine's key has to be proven before a ticket is given.
    add host/client.elfo.test "+requires_preauth"
    kadmin.local -q "ktadd -k /keys/krb5.keytab host/client.elfo.test" >/dev/null
    if [ -n "$PKINIT" ]; then
        kadmin.local -q "cpw -randkey host/client.elfo.test" >/dev/null
        # certificate NAME SECTION KIND: signed by the CA, for the principal of the section.
        certificate() {
            case $3 in
            ec) openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out $1key.pem ;;
            *) openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out $1key.pem ;;
            esac
            openssl req -new -key $1key.pem -subj "/CN=$1" -out $1.csr
            openssl x509 -req -in $1.csr -CA ca.pem -CAkey cakey.pem -CAcreateserial -days 30 \
                -extfile /etc/pkinit.ext -extensions $2 -out $1.pem
        }
        cat > /etc/pkinit.ext <<END
[kdc]
keyUsage = digitalSignature, keyEncipherment, keyAgreement
extendedKeyUsage = 1.3.6.1.5.2.3.5
subjectAltName = otherName:1.3.6.1.5.2.2;SEQUENCE:kdc_name
[client]
keyUsage = digitalSignature, keyEncipherment, keyAgreement
extendedKeyUsage = 1.3.6.1.5.2.3.4
subjectAltName = otherName:1.3.6.1.5.2.2;SEQUENCE:client_name
[kdc_name]
realm = EXP:0,GeneralString:ELFO.TEST
name = EXP:1,SEQUENCE:kdc_principal
[kdc_principal]
type = EXP:0,INTEGER:2
parts = EXP:1,SEQUENCE:kdc_parts
[kdc_parts]
one = GeneralString:krbtgt
two = GeneralString:ELFO.TEST
[client_name]
realm = EXP:0,GeneralString:ELFO.TEST
name = EXP:1,SEQUENCE:client_principal
[client_principal]
type = EXP:0,INTEGER:1
parts = EXP:1,SEQUENCE:client_parts
[client_parts]
one = GeneralString:host
two = GeneralString:client.elfo.test
END
        cd /etc/krb5kdc
        openssl req -x509 -newkey rsa:2048 -nodes -keyout cakey.pem -out ca.pem -days 30 -subj /CN=ca
        certificate kdc kdc rsa
        certificate client client $PKINIT
        cp ca.pem /keys/ca.pem
        cat client.pem clientkey.pem > /keys/client.pem
        openssl pkcs12 -export -in client.pem -inkey clientkey.pem -certfile ca.pem -passout pass: -out /keys/client.p12
        cd /
    fi
    add alice ""
    kadmin.local -q "ktadd -k /keys/alice.keytab alice" >/dev/null
    fi
    krb5kdc
    [ -e /keys/krb5cc_1000 ] || kinit -k -t /keys/alice.keytab -c FILE:/keys/krb5cc_1000 alice@ELFO.TEST
    cat >> /etc/ganesha/ganesha.conf <<END
NFS_KRB5 {
    PrincipalName = nfs;
    KeytabPath = /etc/krb5.keytab;
    Active_KRB5 = true;
}
END
    ;;
*)
    cat >> /etc/ganesha/ganesha.conf <<END
NFS_KRB5 { Active_KRB5 = false; }
END
    ;;
esac
mkdir -p /run/rpcbind /var/run/ganesha
rpcbind -w
rpc.statd --no-notify
exec ganesha.nfsd -F -L /dev/stdout -N ${LOG:-NIV_EVENT} -p /var/run/ganesha/ganesha.pid
