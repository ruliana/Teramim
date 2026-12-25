#!/bin/sh
# The certificates of tests/diff/https.scm (needs openssl): FILE.pem holds
# the certificate and its key. Run only to change them; they last 100 years.
set -e
cd "$(dirname "$0")"
tmp=$(mktemp -d)
always="20200101000000Z 21200101000000Z"

# certificate FILE CURVE ISSUER START END EXTENSION...   (ISSUER may be FILE)
certificate() {
  file=$1 curve=$2 issuer=$3 start=$4 end=$5
  shift 5
  openssl ecparam -name "$curve" -genkey -noout -out "$tmp/$file.key"
  openssl req -new -key "$tmp/$file.key" -subj "/CN=$file" -out "$tmp/$file.csr"
  printf '%s\n' "[ca]" "default_ca=d" "[d]" "database=$tmp/index" "new_certs_dir=$tmp" \
    "default_md=sha256" "policy=p" "rand_serial=yes" "unique_subject=no" "x509_extensions=x" \
    "[p]" "commonName=supplied" "[x]" "$@" >"$tmp/conf"
  : >"$tmp/index"
  [ "$issuer" = "$file" ] && sign=-selfsign || sign="-cert $tmp/$issuer.crt"
  openssl ca -batch -notext -config "$tmp/conf" $sign -keyfile "$tmp/$issuer.key" \
    -startdate "$start" -enddate "$end" -in "$tmp/$file.csr" -out "$tmp/$file.crt" 2>/dev/null
  openssl pkcs8 -topk8 -nocrypt -in "$tmp/$file.key" | cat "$tmp/$file.crt" - >"$file.pem"
}

authority="basicConstraints=critical,CA:TRUE"
certificate authority prime256v1 authority $always "$authority"
certificate localhost prime256v1 authority $always "subjectAltName=DNS:localhost"
certificate address secp521r1 authority $always "subjectAltName=IP:127.0.0.1"
certificate example prime256v1 authority $always "subjectAltName=DNS:example.com,DNS:*.example.org"
certificate self-signed prime256v1 self-signed $always "subjectAltName=DNS:localhost" "$authority"
certificate expired prime256v1 authority 20200101000000Z 20210101000000Z "subjectAltName=DNS:localhost"
certificate not-yet-valid prime256v1 authority 21000101000000Z 21200101000000Z "subjectAltName=DNS:localhost"
rm -r "$tmp"
