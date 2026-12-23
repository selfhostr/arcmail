#!/bin/sh
# Autorité d'horodatage de TEST et réponses de `openssl ts`.
#   sh gen.sh <dossier>     (dans le conteneur arcmail-dev:1, openssl 3.5)
# Les clés privées ne servent qu'à cette génération : ne pas les commiter.
set -eu
cd "$1"
printf 'sceau de test\n' > data.bin
openssl req -x509 -newkey rsa:2048 -nodes -days 36500 -subj '/CN=Arcmail test CA' \
  -addext 'basicConstraints=critical,CA:TRUE' -addext 'keyUsage=critical,keyCertSign,cRLSign' \
  -keyout ca.key -out ca.pem 2>/dev/null
openssl req -newkey rsa:2048 -nodes -subj '/CN=Arcmail test TSA' -keyout tsa.key -out tsa.csr 2>/dev/null
printf 'extendedKeyUsage=critical,timeStamping\nkeyUsage=critical,digitalSignature\n' > tsa.ext
openssl x509 -req -in tsa.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 36500 \
  -extfile tsa.ext -out tsa.pem 2>/dev/null
cat > tsa.cnf <<CNF
[tsa]
default_tsa = test
[test]
serial = serial
signer_cert = tsa.pem
certs = ca.pem
signer_key = tsa.key
signer_digest = sha256
default_policy = 1.3.6.1.4.1.99999.1
digests = sha256
accuracy = secs:1
ess_cert_id_alg = sha256
CNF
echo 01 > serial
# Même requête, octet pour octet, que tsp::request avec le nonce 0x8123456789abcdef.
hash=$(openssl dgst -sha256 -r data.bin | cut -c1-64)
perl -e '$h = join "", @ARGV; $h =~ s/\s//g; print pack("H*", $h)' \
  3044020101 3031300d060960864801650304020105000420 "$hash" 0209008123456789abcdef 0101ff > request.tsq
openssl ts -reply -config tsa.cnf -queryfile request.tsq -out response.tsr 2>/dev/null
openssl ts -verify -queryfile request.tsq -in response.tsr -CAfile ca.pem
openssl ts -query -data data.bin -sha1 -out sha1.tsq 2>/dev/null
openssl ts -reply -config tsa.cnf -queryfile sha1.tsq -out rejected.tsr 2>/dev/null || true
