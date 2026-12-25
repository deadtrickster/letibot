# The TLS fixtures

A throwaway CA and one leaf for `127.0.0.1`, used by `tests/tls_pin.rs`: the client is pointed at
`ca-cert.pem` (the root it pins) and at `other-ca-cert.pem` (a root that is not this server's), and
the test server presents the leaf. Valid to 2036.

`leaf-key.der` is a private key and `leaf-cert.der` is what the rustls server is built from; DER
because the rustls in this tree is compiled without its PEM feature. Nothing here is a secret: the
leaf is for loopback, the CA keys are **not** committed, and a checkout of this repository is not a
trust anchor for anything.

Regenerate with:

```sh
T=$(mktemp -d)
printf 'subjectAltName=IP:127.0.0.1,DNS:localhost\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\n' > "$T/leaf.cnf"
for ca in ca other-ca; do
  openssl req -x509 -newkey rsa:2048 -sha256 -nodes -days 3650 \
    -keyout "$T/$ca-key.pem" -out "$ca-cert.pem" \
    -subj "/CN=letibot mcp test root" \
    -addext 'basicConstraints=critical,CA:TRUE' \
    -addext 'keyUsage=critical,keyCertSign,cRLSign'
done
openssl req -newkey rsa:2048 -nodes -keyout "$T/leaf-key.pem" -out "$T/leaf.csr" -subj '/CN=127.0.0.1'
openssl x509 -req -in "$T/leaf.csr" -CA ca-cert.pem -CAkey "$T/ca-key.pem" -CAcreateserial \
  -days 3650 -sha256 -extfile "$T/leaf.cnf" -out "$T/leaf-cert.pem"
openssl x509 -in "$T/leaf-cert.pem" -outform DER -out leaf-cert.der
openssl pkcs8 -topk8 -nocrypt -in "$T/leaf-key.pem" -outform DER -out leaf-key.der
rm -rf "$T"
```
