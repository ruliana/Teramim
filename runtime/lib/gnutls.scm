;;; (gnutls): guile-gnutls's module, for Teramim.
;;;
;;; guile-gnutls is a C extension of libguile, which Teramim cannot load.
;;; This is its interface (release 5.0.3) over the foreign function
;;; interface and the same library, libgnutls: `https' in (web client)
;;; and programs that use (gnutls) themselves run unchanged. Its manual
;;; is https://gsasl.gitlab.io/guile-gnutls/manual/. Names, argument
;;; order, errors and enum values are guile-gnutls's (guile/src/core.c,
;;; Copyright (C) 2007-2025 Free Software Foundation, LGPL 2.1 or later).
;;;
;;; Not here: OpenPGP keys, which GnuTLS itself dropped in 3.6. Their
;;; procedures throw `error/unimplemented-feature', as libgnutls does.
(define-module (gnutls)
  #:use-module (ice-9 atomic)
  #:use-module (ice-9 custom-ports)
  #:use-module (ice-9 binary-ports)
  #:use-module (ice-9 match)
  #:use-module (rnrs bytevectors)
  #:use-module (srfi srfi-1)
  #:use-module ((srfi srfi-4) #:select (make-u8vector))
  #:use-module (srfi srfi-9)
  #:use-module (srfi srfi-9 gnu)
  #:use-module (system foreign)
  #:use-module (system foreign-library))

;;; ---------------------------------------------------------- the library

(define library
  ;; By the name programs link with: the plain name comes only with the
  ;; development package. Homebrew's directories are not on macOS's own
  ;; search path.
  (or (any (lambda (name)
             (false-if-exception (load-foreign-library name)))
           (if (string-contains %host-type "darwin")
               '("libgnutls.30.dylib"
                 "/opt/homebrew/lib/libgnutls.30.dylib"
                 "/usr/local/lib/libgnutls.30.dylib"
                 "/opt/local/lib/libgnutls.30.dylib")
               '("libgnutls.so.30")))
      ;; A misc-error, which (web client) reports as `gnutls-not-available'.
      (error "the GnuTLS library is not installed: https needs libgnutls 3.6 or later (package libgnutls30, gnutls)")))

(define (foreign-function return name types)
  "The C function NAME, looked up at the first call: programs use few of
them, and an older library lacks some."
  (let ((f #f))
    (lambda arguments
      (unless f
        (set! f (foreign-library-function library name
                                          #:return-type return #:arg-types types)))
      (apply f arguments))))

;;; -------------------------------------------------------------- enums

(define-record-type <enum>
  (make-enum type name value)
  enum?
  (type enum-type)
  (name enum-name)
  (value enum-value))

(define enum-tables (make-hash-table))  ;type -> (value -> enum)

(define (intern-enum! type name value)
  ;; Two names of one value are one object, so `eq?' compares values.
  (let ((table (or (hashq-ref enum-tables type)
                   (let ((table (make-hash-table)))
                     (hashq-set! enum-tables type table)
                     table))))
    (or (hash-ref table value)
        (let ((enum (make-enum type name value)))
          (hash-set! table value enum)
          enum))))

(define (value->enum type value)
  "The enum of VALUE; #f for one that guile-gnutls has no name for."
  (hash-ref (hashq-ref enum-tables type) value))

(define (enum-namer c-name)
  (if c-name
      (let ((name-of (foreign-function '* c-name (list int))))
        (lambda (enum)
          (let ((name (name-of (enum-value enum))))
            (if (null-pointer? name)
                (symbol->string (enum-name enum))
                (pointer->string name)))))
      (lambda (enum) (symbol->string (enum-name enum)))))

(define enum-namers (make-hash-table))  ;type -> (enum -> string)

(set-record-type-printer! <enum>
  (lambda (enum port)
    (format port "#<gnutls-~a-enum ~a>" (enum-type enum)
            ((hashq-ref enum-namers (enum-type enum)) enum))))

;; (TYPE NAMER (NAME VALUE) ...) defines and exports TYPE/NAME for each
;; name and TYPE->string. NAMER is the C function that names a value, or
;; #f. The values are <gnutls/gnutls.h>'s (3.8.14), fixed by its ABI.
(define-syntax-rule (define-enums enum ...)
  (begin (define-enum enum) ...))
(define-syntax define-enum
  (lambda (stx)
    (syntax-case stx ()
      ((_ (type namer (name value) ...))
       (let ((id (lambda parts
                   (datum->syntax #'type (apply symbol-append (syntax->datum #'type) parts)))))
         (with-syntax (((variable ...)
                        (map (lambda (name) (id '/ (syntax->datum name))) #'(name ...)))
                       (->string (id '->string)))
           #'(begin
               (define variable (intern-enum! 'type 'name value)) ...
               (define (->string enum)
                 (unless (and (enum? enum) (eq? (enum-type enum) 'type))
                   (wrong-type '->string 1 enum))
                 ((hashq-ref enum-namers 'type) enum))
               (hashq-set! enum-namers 'type (enum-namer namer))
               (export variable ... ->string))))))))

(define (wrong-type who position value)
  (scm-error 'wrong-type-arg (symbol->string who)
             "Wrong type argument in position ~A: ~S"
             (list position value) (list value)))

(define-enums
  (cipher "gnutls_cipher_get_name"
      (null 1) (arcfour 2) (arcfour-128 2) (3des-cbc 3) (aes-128-cbc 4)
      (aes-256-cbc 5) (arcfour-40 6) (camellia-128-cbc 7) (camellia-256-cbc 8)
      (aes-192-cbc 9) (aes-128-gcm 10) (aes-256-gcm 11) (camellia-192-cbc 12)
      (salsa20-256 13) (estream-salsa20-256 14) (camellia-128-gcm 15)
      (camellia-256-gcm 16) (rc2-40-cbc 17) (des-cbc 18) (aes-128-ccm 19)
      (aes-256-ccm 20) (aes-128-ccm-8 21) (aes-256-ccm-8 22)
      (chacha20-poly1305 23) (gost28147-tc26z-cfb 24) (gost28147-cpa-cfb 25)
      (gost28147-cpb-cfb 26) (gost28147-cpc-cfb 27) (gost28147-cpd-cfb 28)
      (aes-128-cfb8 29) (aes-192-cfb8 30) (aes-256-cfb8 31) (aes-128-xts 32)
      (aes-256-xts 33) (gost28147-tc26z-cnt 34) (chacha20-64 35)
      (chacha20-32 36) (aes-128-siv 37) (aes-256-siv 38) (aes-192-gcm 39)
      (magma-ctr-acpkm 40) (kuznyechik-ctr-acpkm 41) (idea-pgp-cfb 200)
      (3des-pgp-cfb 201) (cast5-pgp-cfb 202) (blowfish-pgp-cfb 203)
      (safer-sk128-pgp-cfb 204) (aes128-pgp-cfb 205) (aes192-pgp-cfb 206)
      (aes256-pgp-cfb 207) (twofish-pgp-cfb 208))
  (kx "gnutls_kx_get_name"
      (rsa 1) (dhe-dss 2) (dhe-rsa 3) (anon-dh 4) (srp 5) (rsa-export 6)
      (srp-rsa 7) (srp-dss 8) (psk 9))
  (params #f
      (rsa-export 1) (dh 2))
  (credentials #f
      (certificate 1) (anon 2) (anonymous 2) (srp 3) (psk 4) (ia 5))
  (mac "gnutls_mac_get_name"
      (unknown 0) (null 1) (md5 2) (sha1 3) (rmd160 4) (md2 5) (sha256 6)
      (sha384 7) (sha512 8) (sha224 9) (sha3-224 10) (sha3-256 11)
      (sha3-384 12) (sha3-512 13) (md5-sha1 14) (gostr-94 15)
      (streebog-256 16) (streebog-512 17) (aead 200) (umac-96 201)
      (umac-128 202) (aes-cmac-128 203) (aes-cmac-256 204) (aes-gmac-128 205)
      (aes-gmac-192 206) (aes-gmac-256 207) (gost28147-tc26z-imit 208)
      (shake-128 209) (shake-256 210) (magma-omac 211) (kuznyechik-omac 212))
  (digest #f
      (null 1) (md5 2) (sha1 3) (rmd160 4) (md2 5) (sha256 6) (sha384 7)
      (sha512 8) (sha224 9) (sha3-224 10) (sha3-256 11) (sha3-384 12)
      (sha3-512 13) (md5-sha1 14) (gostr-94 15) (streebog-256 16)
      (streebog-512 17))
  (compression-method "gnutls_compression_get_name"
      (null 1) (deflate 2))
  (connection-end #f
      (server 1) (client 2))
  (connection-flag #f
      (datagram 4) (nonblock 8) (no-extensions 16) (no-replay-protection 32)
      (no-signal 64) (allow-id-change 128) (enable-false-start 256)
      (force-client-cert 512) (no-tickets 1024) (key-share-top 2048)
      (key-share-top2 4096) (key-share-top3 8192) (post-handshake-auth 16384)
      (no-auto-rekey 32768) (safe-padding-check 65536)
      (enable-early-start 131072) (enable-rawpk 262144) (auto-reauth 524288)
      (enable-early-data 1048576))
  (alert-level #f
      (warning 1) (fatal 2))
  (alert-description #f
      (close-notify 0) (unexpected-message 10) (bad-record-mac 20)
      (decryption-failed 21) (record-overflow 22) (decompression-failure 30)
      (handshake-failure 40) (ssl3-no-certificate 41) (bad-certificate 42)
      (unsupported-certificate 43) (certificate-revoked 44)
      (certificate-expired 45) (certificate-unknown 46) (illegal-parameter 47)
      (unknown-ca 48) (access-denied 49) (decode-error 50) (decrypt-error 51)
      (export-restriction 60) (protocol-version 70) (insufficient-security 71)
      (internal-error 80) (user-canceled 90) (no-renegotiation 100)
      (unsupported-extension 110) (certificate-unobtainable 111)
      (unrecognized-name 112) (unknown-psk-identity 115))
  (handshake-description #f
      (hello-request 0) (client-hello 1) (server-hello 2) (certificate-pkt 11)
      (server-key-exchange 12) (certificate-request 13) (server-hello-done 14)
      (certificate-verify 15) (client-key-exchange 16) (finished 20))
  (certificate-status #f
      (invalid 2) (revoked 32) (signer-not-found 64) (signer-not-ca 128)
      (insecure-algorithm 256) (not-activated 512) (expired 1024)
      (signature-failure 2048) (revocation-data-superseded 4096)
      (unexpected-owner 16384) (revocation-data-issued-in-future 32768)
      (signer-constraints-failure 65536)
      (signer-constraints-failed 65536) (mismatch 131072)
      (purpose-mismatch 262144) (missing-ocsp-status 524288)
      (invalid-ocsp-status 1048576) (unknown-crit-extensions 2097152))
  (certificate-request #f
      (ignore 0) (request 1) (require 2))
  (close-request #f
      (rdwr 0) (wr 1))
  (protocol #f
      (ssl3 1) (ssl-3 1) (tls1-0 2) (tls-1.0 2) (tls1-1 3) (tls-1.1 3) (version-unknown 255))
  (certificate-type "gnutls_certificate_type_get_name"
      (x509 1) (openpgp 2) (rawpk 3))
  (x509-certificate-format #f
      (der 0) (pem 1))
  (x509-subject-alternative-name #f
      (dnsname 1) (rfc822name 2) (uri 3) (ipaddress 4))
  (certificate-print-format #f
      (full 0) (oneline 1) (unsigned-full 2) (compact 3) (full-numbers 4))
  (pk-algorithm "gnutls_pk_get_name"
      (unknown 0) (rsa 1) (dsa 2) (dh 3) (ecdsa 4) (ecc 4) (ec 4)
      (ecdh-x25519 5) (ecdhx 5) (rsa-pss 6) (eddsa-ed25519 7) (gost-01 8)
      (gost-12-256 9) (gost-12-512 10) (ecdh-x448 11) (eddsa-ed448 12)
      (rsa-oaep 13) (mlkem768 14) (mldsa44 15) (mldsa65 16) (mldsa87 17)
      (mlkem1024 18))
  (sign-algorithm "gnutls_sign_get_name"
      (unknown 0) (rsa-sha1 1) (dsa-sha1 2) (rsa-md5 3) (rsa-md2 4)
      (rsa-rmd160 5) (rsa-sha256 6) (rsa-sha384 7) (rsa-sha512 8)
      (rsa-sha224 9) (dsa-sha224 10) (dsa-sha256 11) (ecdsa-sha1 12)
      (ecdsa-sha224 13) (ecdsa-sha256 14) (ecdsa-sha384 15) (ecdsa-sha512 16)
      (dsa-sha384 17) (dsa-sha512 18) (ecdsa-sha3-224 20) (ecdsa-sha3-256 21)
      (ecdsa-sha3-384 22) (ecdsa-sha3-512 23) (dsa-sha3-224 24)
      (dsa-sha3-256 25) (dsa-sha3-384 26) (dsa-sha3-512 27) (rsa-sha3-224 28)
      (rsa-sha3-256 29) (rsa-sha3-384 30) (rsa-sha3-512 31)
      (rsa-pss-sha256 32) (rsa-pss-sha384 33) (rsa-pss-sha512 34)
      (eddsa-ed25519 35) (rsa-raw 36) (ecdsa-secp256r1-sha256 37)
      (ecdsa-secp384r1-sha384 38) (ecdsa-secp521r1-sha512 39)
      (rsa-pss-rsae-sha256 40) (rsa-pss-rsae-sha384 41)
      (rsa-pss-rsae-sha512 42) (gost-94 43) (gost-256 44) (gost-512 45)
      (eddsa-ed448 46) (mldsa44 47) (mldsa65 48) (mldsa87 49))
  (psk-key-format #f
      (raw 0) (hex 1))
  (random-level #f
      (nonce 0) (random 1) (key 2))
  (key-usage #f
      (digital-signature 128) (non-repudiation 64) (key-encipherment 32)
      (data-encipherment 16) (key-agreement 8) (key-cert-sign 4) (crl-sign 2)
      (encipher-only 1) (decipher-only 32768))
  (certificate-verify #f
      (disable-ca-sign 1) (allow-x509-v1-ca-crt 0) (allow-x509-v1-ca-certificate 0) (do-not-allow-same 4)
      (allow-any-x509-v1-ca-crt 8)
      (allow-any-x509-v1-ca-certificate 8) (allow-sign-rsa-md2 16)
      (allow-sign-rsa-md5 32))
  (error "gnutls_strerror"
      (success 0) (unsupported-version-packet -8)
      (tls-packet-decoding-error -9) (unexpected-packet-length -9)
      (invalid-session -10) (fatal-alert-received -12) (unexpected-packet -15)
      (warning-alert-received -16) (error-in-finished-packet -18)
      (unexpected-handshake-packet -19) (decryption-failed -24)
      (memory-error -25) (decompression-failed -26) (compression-failed -27)
      (again -28) (expired -29) (db-error -30) (srp-pwd-error -31)
      (keyfile-error -31) (insufficient-credentials -32)
      (insuficient-credentials -32) (insufficient-cred -32)
      (insuficient-cred -32) (hash-failed -33) (base64-decoding-error -34)
      (rehandshake -37) (got-application-data -38) (record-limit-reached -39)
      (encryption-failed -40) (pk-encryption-failed -44)
      (pk-decryption-failed -45) (pk-sign-failed -46)
      (x509-unsupported-critical-extension -47) (key-usage-violation -48)
      (no-certificate-found -49) (invalid-request -50)
      (short-memory-buffer -51) (interrupted -52) (push-error -53)
      (pull-error -54) (received-illegal-parameter -55)
      (requested-data-not-available -56) (pkcs1-wrong-pad -57)
      (received-illegal-extension -58) (internal-error -59)
      (dh-prime-unacceptable -63) (file-error -64)
      (too-many-empty-packets -78) (unknown-pk-algorithm -80)
      (too-many-handshake-packets -81) (received-disallowed-name -82)
      (certificate-required -112) (no-temporary-rsa-params -84)
      (no-compression-algorithms -86) (no-cipher-suites -87)
      (openpgp-getkey-failed -88) (pk-sig-verify-failed -89)
      (illegal-srp-username -90) (srp-pwd-parsing-error -91)
      (keyfile-parsing-error -91) (no-temporary-dh-params -93)
      (asn1-element-not-found -67) (asn1-identifier-not-found -68)
      (asn1-der-error -69) (asn1-value-not-found -70) (asn1-generic-error -71)
      (asn1-value-not-valid -72) (asn1-tag-error -73) (asn1-tag-implicit -74)
      (asn1-type-any-error -75) (asn1-syntax-error -76)
      (asn1-der-overflow -77) (openpgp-uid-revoked -79)
      (certificate-error -43) (x509-certificate-error -43)
      (certificate-key-mismatch -60) (unsupported-certificate-type -61)
      (x509-unknown-san -62) (openpgp-fingerprint-unsupported -94)
      (x509-unsupported-attribute -95) (unknown-hash-algorithm -96)
      (unknown-pkcs-content-type -97) (unknown-pkcs-bag-type -98)
      (invalid-password -99) (mac-verify-failed -100) (constraint-error -101)
      (warning-ia-iphf-received -102) (warning-ia-fphf-received -103)
      (ia-verify-failed -104) (unknown-algorithm -105)
      (unsupported-signature-algorithm -106) (safe-renegotiation-failed -107)
      (unsafe-renegotiation-denied -108) (unknown-srp-username -109)
      (premature-termination -110) (malformed-cidr -111)
      (base64-encoding-error -201) (incompatible-gcrypt-library -202)
      (incompatible-crypto-library -202) (incompatible-libtasn1-library -203)
      (openpgp-keyring-error -204) (x509-unsupported-oid -205)
      (random-failed -206) (base64-unexpected-header-error -207)
      (openpgp-subkey-error -208) (crypto-already-registered -209)
      (already-registered -209) (handshake-too-large -210)
      (cryptodev-ioctl-error -211) (cryptodev-device-error -212)
      (channel-binding-not-available -213) (bad-cookie -214)
      (openpgp-preferred-key-error -215)
      (incompat-dsa-key-with-tls-protocol -216) (insufficient-security -217)
      (heartbeat-pong-received -292) (heartbeat-ping-received -293)
      (unrecognized-name -294) (pkcs11-error -300) (pkcs11-load-error -301)
      (parsing-error -302) (pkcs11-pin-error -303) (pkcs11-slot-error -305)
      (locking-error -306) (pkcs11-attribute-error -307)
      (pkcs11-device-error -308) (pkcs11-data-error -309)
      (pkcs11-unsupported-feature-error -310) (pkcs11-key-error -311)
      (pkcs11-pin-expired -312) (pkcs11-pin-locked -313)
      (pkcs11-session-error -314) (pkcs11-signature-error -315)
      (pkcs11-token-error -316) (pkcs11-user-error -317)
      (crypto-init-failed -318) (timedout -319) (user-error -320)
      (ecc-no-supported-curves -321) (ecc-unsupported-curve -322)
      (pkcs11-requested-object-not-availble -323)
      (certificate-list-unsorted -324) (illegal-parameter -325)
      (no-priorities-were-set -326) (x509-unsupported-extension -327)
      (session-eof -328) (tpm-error -329) (tpm-key-password-error -330)
      (tpm-srk-password-error -331) (tpm-session-error -332)
      (tpm-key-not-found -333) (tpm-uninitialized -334) (tpm-no-lib -335)
      (no-certificate-status -340) (ocsp-response-error -341)
      (random-device-error -342) (auth-error -343)
      (no-application-protocol -344) (sockets-init-error -345)
      (key-import-failed -346) (inappropriate-fallback -347)
      (certificate-verification-error -348) (privkey-verification-error -349)
      (unexpected-extensions-length -350) (asn1-embedded-null-in-string -351)
      (self-test-error -400) (no-self-test -401) (lib-in-error-state -402)
      (pk-generation-error -403) (idna-error -404) (need-fallback -405)
      (session-user-id-changed -406) (handshake-during-false-start -407)
      (unavailable-during-handshake -408) (pk-invalid-pubkey -409)
      (pk-invalid-privkey -410) (not-yet-activated -411)
      (invalid-utf8-string -412) (no-embedded-data -413)
      (invalid-utf8-email -414) (invalid-password-string -415)
      (certificate-time-error -416) (record-overflow -417)
      (asn1-time-error -418) (incompatible-sig-with-key -419)
      (pk-invalid-pubkey-params -420) (pk-no-validation-params -421)
      (ocsp-mismatch-with-certs -422) (no-common-key-share -423)
      (reauth-request -424) (too-many-matches -425)
      (crl-verification-error -426) (missing-extension -427)
      (db-entry-exists -428) (early-data-rejected -429)
      (unimplemented-feature -1250) (int-ret-0 -1251) (int-check-again -1252)
      (application-error-max -65000) (application-error-min -65500))
  (openpgp-certificate-format #f
      (raw 0) (base64 1))
  (server-name-type #f
      (dns 1))
  (privkey #f
      (import-auto-release 1) (import-copy 2) (disable-callbacks 4)
      (sign-flag-tls1-rsa 16) (flag-provable 32) (flag-export-compat 64)
      (sign-flag-rsa-pss 128) (flag-reproducible 256) (flag-ca 512))
  (oid #f
      (x520-country-name "2.5.4.6") (x520-organization-name "2.5.4.10")
      (x520-organizational-unit-name "2.5.4.11") (x520-common-name "2.5.4.3")
      (x520-locality-name "2.5.4.7") (x520-state-or-province-name "2.5.4.8")
      (x520-initials "2.5.4.43") (x520-generation-qualifier "2.5.4.44")
      (x520-surname "2.5.4.4") (x520-given-name "2.5.4.42")
      (x520-title "2.5.4.12") (x520-dn-qualifier "2.5.4.46")
      (x520-pseudonym "2.5.4.65") (x520-postalcode "2.5.4.17")
      (x520-name "2.5.4.41") (ldap-dc "0.9.2342.19200300.100.1.25")
      (ldap-uid "0.9.2342.19200300.100.1.1")
      (pkcs9-email "1.2.840.113549.1.9.1")
      (pkix-date-of-birth "1.3.6.1.5.5.7.9.1")
      (pkix-place-of-birth "1.3.6.1.5.5.7.9.2")
      (pkix-gender "1.3.6.1.5.5.7.9.3")
      (pkix-country-of-citizenship "1.3.6.1.5.5.7.9.4")
      (pkix-country-of-residence "1.3.6.1.5.5.7.9.5")
      (aia "1.3.6.1.5.5.7.1.1") (ad-ocsp "1.3.6.1.5.5.7.48.1")
      (ad-caissuers "1.3.6.1.5.5.7.48.2"))
  (ecc-curve "gnutls_ecc_curve_get_name"
      (invalid 0) (secp224r1 1) (secp256r1 2) (secp384r1 3) (secp521r1 4)
      (secp192r1 5) (x25519 6) (ed25519 7) (gost256cpa 8) (gost256cpb 9)
      (gost256cpc 10) (gost256cpxa 11) (gost256cpxb 12) (gost512a 13)
      (gost512b 14) (gost512c 15) (gost256a 16) (gost256b 17) (gost256c 18)
      (gost256d 19) (x448 20) (ed448 21)))

;;; ------------------------------------------------------------- objects

;; What guile-gnutls calls a smob: a pointer that GnuTLS allocated, freed
;; when the object dies. PROPERTIES holds what must live as long as it
;; does (credentials, a transport port) and what C does not tell again
;; (the algorithm of a hash).
(define-record-type <object>
  (make-object type pointer properties)
  object?
  (type object-type)
  (pointer object-pointer)
  (properties object-properties set-object-properties!))

(set-record-type-printer! <object>
  (lambda (object port)
    (format port "#<~a ~a>" (object-type object)
            (number->string (pointer-address (object-pointer object)) 16))))

(define (object-ref object key)
  (assq-ref (object-properties object) key))

(define (object-set! object key value)
  (set-object-properties! object (assq-set! (object-properties object) key value)))

(define (keep! object other)
  "Keep OTHER alive as long as OBJECT."
  (set-object-properties! object (cons (cons 'keeps other) (object-properties object))))

(define (is? type value)
  (and (object? value) (eq? (object-type value) type)))

(define (free-with name)
  "A procedure that has the C function NAME free a pointer when it dies."
  (let ((free #f))
    (lambda (pointer)
      (unless free (set! free (foreign-library-pointer library name)))
      (set-pointer-finalizer! pointer free)
      pointer)))

(define (free-after-gc name)
  "The same for a C function of two arguments, the second NULL, which a
pointer finalizer cannot call: each new object frees those that died."
  (let ((dead (make-guardian))
        (free (foreign-function void name '(* *))))
    (lambda (pointer)
      (let loop ((old (dead)))
        (when old
          (free old %null-pointer)
          (loop (dead))))
      (dead pointer)
      pointer)))

(define object-owners (make-hash-table)) ;type -> (pointer -> pointer)

(define-syntax define-objects
  (lambda (stx)
    (syntax-case stx ()
      ((_ (type own) ...)
       (with-syntax (((type? ...)
                      (map (lambda (type)
                             (datum->syntax type (symbol-append (syntax->datum type) '?)))
                           #'(type ...))))
         #'(begin
             (begin (hashq-set! object-owners 'type own)
                    (define (type? value) (is? 'type value))
                    (export type?))
             ...))))))

(define-objects
  (session (free-with "gnutls_deinit"))
  (anonymous-client-credentials (free-with "gnutls_anon_free_client_credentials"))
  (anonymous-server-credentials (free-with "gnutls_anon_free_server_credentials"))
  (dh-parameters (free-with "gnutls_dh_params_deinit"))
  (certificate-credentials (free-with "gnutls_certificate_free_credentials"))
  (srp-server-credentials (free-with "gnutls_srp_free_server_credentials"))
  (srp-client-credentials (free-with "gnutls_srp_free_client_credentials"))
  (psk-server-credentials (free-with "gnutls_psk_free_server_credentials"))
  (psk-client-credentials (free-with "gnutls_psk_free_client_credentials"))
  (x509-certificate (free-with "gnutls_x509_crt_deinit"))
  (x509-private-key (free-with "gnutls_x509_privkey_deinit"))
  (public-key (free-with "gnutls_pubkey_deinit"))
  (private-key (free-with "gnutls_privkey_deinit"))
  (hmac (free-after-gc "gnutls_hmac_deinit"))
  (hash (free-after-gc "gnutls_hash_deinit"))
  (aead-cipher (free-with "gnutls_aead_cipher_deinit"))
  (cipher (free-with "gnutls_cipher_deinit")))

(define (adopt type pointer)
  (make-object type ((hashq-ref object-owners type) pointer) '()))

;;; -------------------------------------------------------------- errors

(define (throw-error who code . arguments)
  (apply throw 'gnutls-error (value->enum 'error code) who arguments))

(define-syntax-rule (define-public-procedure (name . formals) body ...)
  (begin (export name)
         (define* (name . formals) body ...)))

(set-exception-printer! 'gnutls-error
  (lambda (port key args default-printer)
    (match args
      (((? enum? err) who . rest)
       (format port "GnuTLS error in ~a: ~a~{ ~s~}" who (error->string err) rest))
      (_ (default-printer)))))

;;; -------------------------------------------------- calling into the C

;; One argument of a C call. A Scheme value goes in through MAKE, which
;; checks it, and becomes the C arguments PASS lists (a bytevector is
;; two: address and length). An output is memory that MAKE allocates and
;; TAKE reads after the call. TAKE is #f for the others.
(define-record-type <kind>
  (make-kind types make pass take)
  kind?
  (types kind-types)
  (make kind-make)
  (pass kind-pass)
  (take kind-take))

(define (input types check pass)
  (make-kind types
             (lambda (fail value) (if (check value) value (fail)))
             pass #f))

(define (constant type value)
  (make-kind (list type) (lambda (fail) value) list #f))

(define integer (input (list unsigned-int) exact-integer? list))
(define size (input (list size_t) exact-integer? list))
(define seconds (input (list long) exact-integer? list))
(define boolean (input (list unsigned-int) (const #t) (lambda (x) (list (if x 1 0)))))
(define text (input '(*) string? (lambda (string) (list (string->pointer string)))))
(define optional-text
  (input '(*) (lambda (x) (or (not x) (string? x)))
         (lambda (x) (list (if x (string->pointer x) %null-pointer)))))
(define bytes
  (input (list '* size_t) bytevector?
         (lambda (bv) (list (bytevector->pointer bv) (bytevector-length bv)))))

(define (object type)
  (input '(*) (lambda (value) (is? type value))
         (lambda (value) (list (object-pointer value)))))
(define (enum-of-type type)
  (lambda (value) (and (enum? value) (eq? (enum-type value) type))))
(define (enum type)
  (input (list int) (enum-of-type type) (lambda (value) (list (enum-value value)))))
(define (flags type)
  (input (list unsigned-int)
         (lambda (values) (and (list? values) (every (enum-of-type type) values)))
         (lambda (values) (list (apply logior (map enum-value values))))))
(define oid
  (input '(*) (enum-of-type 'oid)
         (lambda (value) (list (string->pointer (enum-value value))))))

;; gnutls_datum_t: the address of some bytes and their number. The bytes
;; are copied behind it, so that one object keeps both alive.
(define datum-size (* 2 (sizeof '*)))
(define (first-bytes bv size)
  "A copy of the first SIZE bytes of BV."
  (let ((copy (make-bytevector size)))
    (bytevector-copy! bv 0 copy 0 size)
    copy))
(define (bytes->u8vector bv)
  "BV as what `u8vector?' accepts, which guile-gnutls returns in places."
  (let ((copy (make-u8vector (bytevector-length bv))))
    (bytevector-copy! bv 0 copy 0 (bytevector-length bv))
    copy))
(define (bytes->datum data)
  (let* ((datum (make-bytevector (+ datum-size (bytevector-length data)) 0))
         (pointer (bytevector->pointer datum)))
    (bytevector-copy! data 0 datum datum-size (bytevector-length data))
    (bytevector-uint-set! datum 0 (+ (pointer-address pointer) datum-size)
                          (native-endianness) (sizeof '*))
    (bytevector-u32-native-set! datum (sizeof '*) (bytevector-length data))
    pointer))
(define (datum->bytes pointer)
  "A copy of the bytes, #f when there are none (a NULL address)."
  (let ((data (dereference-pointer pointer))
        (size (bytevector-u32-native-ref (pointer->bytevector pointer datum-size)
                                         (sizeof '*))))
    (and (not (null-pointer? data))
         (first-bytes (if (zero? size) #vu8() (pointer->bytevector data size)) size))))
(define datum (input '(*) bytevector? (lambda (data) (list (bytes->datum data)))))
(define optional-datum
  (input '(*) (lambda (x) (or (not x) (bytevector? x)))
         (lambda (x) (list (if x (bytes->datum x) %null-pointer)))))
(define string-or-datum
  (input '(*) (lambda (x) (or (string? x) (bytevector? x)))
         (lambda (x) (list (bytes->datum (if (string? x) (string->utf8 x) x))))))

(define (output size take)
  (make-kind '(*) (lambda (fail) (make-bytevector size 0))
             (lambda (bv) (list (bytevector->pointer bv)))
             take))
(define (address-in bv)
  (make-pointer (bytevector-uint-ref bv 0 (native-endianness) (sizeof '*))))
(define integer-out (output 4 (lambda (bv) (bytevector-u32-native-ref bv 0))))
(define boolean-out (output 4 (lambda (bv) (not (zero? (bytevector-u32-native-ref bv 0))))))
(define (enum-out type)
  (output 4 (lambda (bv) (value->enum type (bytevector-s32-native-ref bv 0)))))
(define (object-out type)
  (output (sizeof '*) (lambda (bv) (adopt type (address-in bv)))))
(define free!
  ;; GnuTLS exports the variable that holds its `free'.
  (let ((free #f))
    (lambda (pointer)
      (unless free
        (set! free (pointer->procedure
                    void
                    (dereference-pointer (foreign-library-pointer library "gnutls_free"))
                    '(*))))
      (free pointer))))
(define datum-out
  (output datum-size
          (lambda (bv)
            (let ((data (datum->bytes (bytevector->pointer bv))))
              (free! (address-in bv))
              data))))

(define (fresh type)
  "An empty object of TYPE, for the call to fill."
  (make-kind '(*) (lambda (fail) ((hashq-ref makers type)))
             (lambda (object) (list (object-pointer object)))
             identity))

;; A buffer and its size, where the call leaves the number of bytes it
;; wrote; a call that finds it too small is made again with a larger one.
(define (buffer take)
  (make-kind '(* *)
             (lambda (fail) (make-buffer 256))
             (match-lambda
               (#(bv size) (list (bytevector->pointer bv) (bytevector->pointer size))))
             (match-lambda
               (#(bv size)
                (take (first-bytes bv (bytevector-uint-ref size 0 (native-endianness)
                                                           (sizeof size_t))))))))
(define (make-buffer length)
  (let ((size (make-bytevector (sizeof size_t))))
    (bytevector-uint-set! size 0 length (native-endianness) (sizeof size_t))
    (vector (make-bytevector length 0) size)))
(define (larger-buffer old)
  (match old
    (#(bv _) (make-buffer (* 2 (bytevector-length bv))))
    (_ old)))
(define buffer-of-bytes (buffer identity))
(define buffer-of-u8 (buffer bytes->u8vector))
(define buffer-of-text
  (buffer (lambda (bv)
            (let ((end (or (list-index zero? (bytevector->u8-list bv))
                           (bytevector-length bv))))
              (if (zero? end)
                  ""
                  (pointer->string (bytevector->pointer bv) end))))))

;; What a call returns: the C type, and a procedure of the caller's name,
;; the C value and a thunk for the outputs, which hold something only
;; after a success.
(define-record-type <result>
  (make-result type return)
  result?
  (type result-type)
  (return result-return))

(define nothing (make-result void (lambda (who value outs) *unspecified*)))
(define (code-result failed? return)
  (make-result int (lambda (who code outs)
                     (when (failed? code) (throw-error who code))
                     (return code outs))))
(define nonzero? (negate zero?))
(define success (code-result nonzero? (lambda (code outs) *unspecified*)))
(define outputs (code-result nonzero? (lambda (code outs) (apply values (outs)))))
(define count (code-result negative? (lambda (code outs) code)))
(define outputs-if-available
  (make-result int (lambda (who code outs)
                     (cond ((zero? code) (apply values (outs)))
                           ((= code (enum-value error/requested-data-not-available)) #f)
                           (else (throw-error who code))))))
(define number (make-result int (lambda (who value outs) value)))
(define number-of-bytes (make-result size_t (lambda (who value outs) value)))
(define time (make-result long (lambda (who value outs) value)))
(define truth (make-result int (lambda (who value outs) (nonzero? value))))
(define (enum-result type)
  (make-result int (lambda (who value outs)
                     (when (negative? value) (throw-error who value))
                     (apply values (value->enum type value) (outs)))))
(define text-result
  (make-result '* (lambda (who pointer outs)
                    (and (not (null-pointer? pointer)) (pointer->string pointer)))))
(define (enum-list type)
  (make-result '* (lambda (who pointer outs)
                    (let loop ((address (pointer-address pointer)))
                      (match (parse-c-struct (make-pointer address) (list int))
                        ((0) '())
                        ((value) (cons (value->enum type value)
                                       (loop (+ address (sizeof int))))))))))

(define (gnutls-function c-name result kinds)
  "A procedure that calls the C function C-NAME. It takes the caller's
name and arguments, for errors, and for each of KINDS a list: the value, or
nothing for a constant or an output."
  (let ((call (foreign-function (result-type result) c-name (append-map kind-types kinds)))
        (short-buffer (enum-value error/short-memory-buffer)))
    (lambda (who arguments . inputs)
      (let loop ((made (map (lambda (kind value)
                              (apply (kind-make kind)
                                     (lambda ()
                                       (wrong-type who
                                                   (1+ (list-index (lambda (x) (eq? x (car value)))
                                                                   arguments))
                                                   (car value)))
                                     value))
                            kinds inputs)))
        (let ((value (apply call (append-map (lambda (kind x) ((kind-pass kind) x))
                                             kinds made))))
          (if (eqv? value short-buffer)
              (loop (map larger-buffer made))
              (call-with-values
                  (lambda ()
                    ((result-return result) who value
                     (lambda ()
                       (append-map (lambda (kind x)
                                     (if (kind-take kind) (list ((kind-take kind) x)) '()))
                                   kinds made))))
                (lambda results
                  (still-alive made)
                  (apply values results)))))))))

(define (still-alive objects)
  "The objects of a call live up to here: a result may be read from their
memory."
  #t)
(set! still-alive still-alive)          ;keeps the call from being optimized away

(define-syntax-rule (define-gnutls (name formal ...) c-name result (kind . value) ...)
  (begin
    (export name)
    (define name
      (let ((call (gnutls-function c-name result (list kind ...))))
        (define (name formal ...)
          (call 'name (list formal ...) (list . value) ...))
        name))))

;; TYPE -> a thunk that makes an empty object (`fresh').
(define makers (make-hash-table))
(define-syntax-rule (define-maker type c-name)
  (hashq-set! makers 'type
              (let ((call (gnutls-function c-name outputs (list (object-out 'type)))))
                (lambda () (call 'type '() '())))))
(define-maker dh-parameters "gnutls_dh_params_init")
(define-maker x509-certificate "gnutls_x509_crt_init")
(define-maker x509-private-key "gnutls_x509_privkey_init")
(define-maker public-key "gnutls_pubkey_init")
(define-maker private-key "gnutls_privkey_init")

(define-gnutls (fatal-error? error) "gnutls_error_is_fatal" truth ((enum 'error) error))

(define session (object 'session))
(define x509-format (enum 'x509-certificate-format))
(define no-flags (constant unsigned-int 0))
(define null (constant '* %null-pointer))

(define-gnutls (gnutls-version) "gnutls_check_version" text-result (null))

;;; ------------------------------------------------------------ sessions

(define initialize-session
  (gnutls-function "gnutls_init" outputs (list (object-out 'session) integer)))

(define-public-procedure (make-session end . flags)
  (unless ((enum-of-type 'connection-end) end)
    (wrong-type 'make-session 1 end))
  (for-each (lambda (flag position)
              (unless ((enum-of-type 'connection-flag) flag)
                (wrong-type 'make-session position flag)))
            flags (iota (length flags) 2))
  (let ((bits (apply logior (map enum-value (cons end flags)))))
    (initialize-session 'make-session (list bits) '() (list bits))))

(define-gnutls (bye session how)
  "gnutls_bye" success (session session) ((enum 'close-request) how))
(define-gnutls (handshake session) "gnutls_handshake" success (session session))
(define-gnutls (rehandshake session) "gnutls_rehandshake" success (session session))
(define-gnutls (reauthenticate session)
  "gnutls_reauth" success (session session) (no-flags))
(define-gnutls (alert-get session)
  "gnutls_alert_get" (enum-result 'alert-description) (session session))
(define-gnutls (alert-send session level alert)
  "gnutls_alert_send" success
  (session session) ((enum 'alert-level) level) ((enum 'alert-description) alert))
(define-gnutls (session-cipher session)
  "gnutls_cipher_get" (enum-result 'cipher) (session session))
(define-gnutls (session-kx session)
  "gnutls_kx_get" (enum-result 'kx) (session session))
(define-gnutls (session-mac session)
  "gnutls_mac_get" (enum-result 'mac) (session session))
(define-gnutls (session-compression-method session)
  "gnutls_compression_get" (enum-result 'compression-method) (session session))
(define-gnutls (session-certificate-type session)
  "gnutls_certificate_type_get" (enum-result 'certificate-type) (session session))
(define-gnutls (session-protocol session)
  "gnutls_protocol_get_version" (enum-result 'protocol) (session session))
(define-gnutls (session-authentication-type session)
  "gnutls_auth_get_type" (enum-result 'credentials) (session session))
(define-gnutls (session-server-authentication-type session)
  "gnutls_auth_server_get_type" (enum-result 'credentials) (session session))
(define-gnutls (session-client-authentication-type session)
  "gnutls_auth_client_get_type" (enum-result 'credentials) (session session))

(define-gnutls (session-peer-certificate-chain session)
  "gnutls_certificate_get_peers"
  (make-result '* (lambda (who chain outs)
                    (if (null-pointer? chain)
                        '()
                        (map (lambda (i)
                               (bytes->u8vector
                                (datum->bytes (make-pointer (+ (pointer-address chain)
                                                               (* i datum-size))))))
                             (iota (car (outs)))))))
  (session session) (integer-out))
(define-gnutls (session-our-certificate-chain session)
  "gnutls_certificate_get_ours"
  (make-result '* (lambda (who certificate outs)
                    (if (null-pointer? certificate)
                        '()
                        (list (bytes->u8vector (datum->bytes certificate))))))
  (session session))

(define-gnutls (set-server-session-certificate-request! session request)
  "gnutls_certificate_server_set_request" nothing
  (session session) ((enum 'certificate-request) request))
(define-gnutls (set-session-default-priority! session)
  "gnutls_set_default_priority" success (session session))
(define-gnutls (set-session-dh-prime-bits! session bits)
  "gnutls_dh_set_prime_bits" nothing (session session) (integer bits))
(define-gnutls (cipher-suite->string kx cipher mac)
  "gnutls_cipher_suite_get_name" text-result
  ((enum 'kx) kx) ((enum 'cipher) cipher) ((enum 'mac) mac))

;; An invalid string is reported with the position of its error.
(define set-priorities
  (gnutls-function "gnutls_priority_set_direct"
                   (make-result int (lambda (who code outs) (cons code (outs))))
                   (list session (input '(*) pointer? list) (output (sizeof '*) address-in))))
(define-public-procedure (set-session-priorities! session priorities)
  (unless (session? session) (wrong-type 'set-session-priorities! 1 session))
  (unless (string? priorities) (wrong-type 'set-session-priorities! 2 priorities))
  (let ((start (string->pointer priorities)))
    (match (set-priorities 'set-session-priorities! (list session start)
                           (list session) (list start) '())
      ((0 _) *unspecified*)
      ((code end)
       (if (= code (enum-value error/invalid-request))
           (throw-error 'set-session-priorities! code
                        (- (pointer-address end) (pointer-address start)))
           (throw-error 'set-session-priorities! code))))))

(define set-server-name
  (gnutls-function "gnutls_server_name_set" success
                   (list session (enum 'server-name-type) bytes)))
(define-public-procedure (set-session-server-name! session type name)
  (unless (string? name) (wrong-type 'set-session-server-name! 3 name))
  (set-server-name 'set-session-server-name! (list session type)
                   (list session) (list type) (list (string->utf8 name))))

(define set-credentials
  (gnutls-function "gnutls_credentials_set" success (list session integer (input '(*) object? (lambda (x) (list (object-pointer x)))))))
(define-public-procedure (set-session-credentials! session credentials)
  (let ((kind (match (and (object? credentials) (object-type credentials))
                ('certificate-credentials credentials/certificate)
                ((or 'anonymous-client-credentials 'anonymous-server-credentials)
                 credentials/anon)
                ((or 'srp-client-credentials 'srp-server-credentials) credentials/srp)
                ((or 'psk-client-credentials 'psk-server-credentials) credentials/psk)
                (_ (wrong-type 'set-session-credentials! 2 credentials)))))
    (set-credentials 'set-session-credentials! (list session credentials)
                     (list session) (list (enum-value kind)) (list credentials))
    ;; GnuTLS keeps the pointer.
    (keep! session credentials)))

;;; ----------------------------------------------------------- transport

(define set-transport
  (gnutls-function "gnutls_transport_set_ptr" nothing (list session (input (list uintptr_t) exact-integer? list))))
(define set-push
  (gnutls-function "gnutls_transport_set_push_function" nothing
                   (list session (input '(*) pointer? list))))
(define set-pull
  (gnutls-function "gnutls_transport_set_pull_function" nothing
                   (list session (input '(*) pointer? list))))

(define-public-procedure (set-session-transport-fd! session fd)
  (set-transport 'set-session-transport-fd! (list session fd) (list session) (list fd))
  (object-set! session 'fd fd))

;; GnuTLS hands back a number, the port's key here.
(define transport-ports (make-weak-value-hash-table))
(define next-transport (make-atomic-box 1))
(define (new-transport-key!)
  (let* ((key (atomic-box-ref next-transport)))
    (if (eqv? key (atomic-box-compare-and-swap! next-transport key (1+ key)))
        key
        (new-transport-key!))))
(define (transport-port key)
  (hashv-ref transport-ports (pointer-address key)))
(define push-to-port
  (delay (procedure->pointer
          ssize_t
          (lambda (key data size)
            (let ((port (transport-port key)))
              (put-bytevector port (pointer->bytevector data size))
              (force-output port)
              size))
          (list '* '* size_t))))
(define pull-from-port
  (delay (procedure->pointer
          ssize_t
          (lambda (key data size)
            (let ((n (get-bytevector-n! (transport-port key)
                                        (pointer->bytevector data size) 0 size)))
              (if (eof-object? n) 0 n)))
          (list '* '* size_t))))

(define-public-procedure (set-session-transport-port! session port)
  (unless (port? port) (wrong-type 'set-session-transport-port! 2 port))
  (let ((key (new-transport-key!)))
    (define (set set-it! value)
      (set-it! 'set-session-transport-port! (list session) (list session) (list value)))
    (hashv-set! transport-ports key port)
    (set set-transport key)
    (set set-push (force push-to-port))
    (set set-pull (force pull-from-port))
    (object-set! session 'fd #f)
    (object-set! session 'transport port)))

;;; -------------------------------------------------------- record layer

(define-gnutls (record-get-direction session)
  "gnutls_record_get_direction" number (session session))
(define bytes-moved
  (make-result ssize_t (lambda (who n outs)
                         (when (negative? n) (throw-error who n))
                         n)))
(define-gnutls (record-send session array)
  "gnutls_record_send" bytes-moved (session session) (bytes array))
(define-gnutls (record-receive! session array)
  "gnutls_record_recv" bytes-moved (session session) (bytes array))

(define (record-mover c-name who)
  "A read or write procedure of a record port. It returns #f when the
socket is not ready: the port then waits for it as for any socket, so other
threads and fibers run meanwhile."
  (let ((move (foreign-function ssize_t c-name (list '* '* size_t)))
        (again (enum-value error/again))
        (interrupted (enum-value error/interrupted))
        (premature-end (enum-value error/premature-termination)))
    (lambda (session bv start count)
      (let loop ()
        (let ((n (move (object-pointer session) (bytevector->pointer bv start) count)))
          (cond ((>= n 0) n)
                ((= n interrupted) (loop))
                ((= n again) (if (object-ref session 'fd) #f (loop)))
                ;; Servers that close without TLS's goodbye.
                ((and (= n premature-end) (eq? who 'read_from_session_record_port)) 0)
                (else (throw-error who n))))))))
(define read-record (record-mover "gnutls_record_recv" 'read_from_session_record_port))
(define write-record (record-mover "gnutls_record_send" 'write_to_session_record_port))

;; Record port -> an atomic box of its close procedure. The box does not
;; hold the port, which is closed when it is garbage.
(define close-procedures (make-weak-key-hash-table))

(define (make-record-port session)
  (define close (make-atomic-box #f))
  (define port
    (make-custom-port
     #:id "gnutls-session-port"
     #:read (lambda (port bv start count) (read-record session bv start count))
     #:write (lambda (port bv start count) (write-record session bv start count))
     #:read-wait-fd (lambda (port) (object-ref session 'fd))
     #:write-wait-fd (lambda (port) (object-ref session 'fd))
     #:close (lambda (port)
               (object-set! session 'record-port #f)
               (and=> (atomic-box-ref close) (lambda (close) (close port))))
     #:close-on-gc? #t))
  (setvbuf port 'none)
  (hashq-set! close-procedures port close)
  port)

(define-public-procedure (session-record-port session #:optional close)
  (unless (session? session) (wrong-type 'session-record-port 1 session))
  (let ((port (or (object-ref session 'record-port)
                  (let ((port (make-record-port session)))
                    (object-set! session 'record-port port)
                    port))))
    (when close (set-session-record-port-close! port close))
    port))

(define-public-procedure (set-session-record-port-close! port close)
  (let ((box (and (port? port) (hashq-ref close-procedures port))))
    (unless box (wrong-type 'set-session-record-port-close! 1 port))
    (unless (procedure? close) (wrong-type 'set-session-record-port-close! 2 close))
    (atomic-box-set! box close)))

;;; --------------------------------------------- Diffie-Hellman parameters

(define dh-parameters (object 'dh-parameters))

(define-gnutls (make-dh-parameters bits)
  "gnutls_dh_params_generate2" outputs ((fresh 'dh-parameters)) (integer bits))
(define-gnutls (pkcs3-import-dh-parameters array format)
  "gnutls_dh_params_import_pkcs3" outputs
  ((fresh 'dh-parameters)) (datum array) (x509-format format))
(define-gnutls (pkcs3-export-dh-parameters dh-params format)
  "gnutls_dh_params_export_pkcs3" outputs
  (dh-parameters dh-params) (x509-format format) (buffer-of-u8))

;;; --------------------------------------------------------- credentials

(define-gnutls (make-anonymous-server-credentials)
  "gnutls_anon_allocate_server_credentials" outputs
  ((object-out 'anonymous-server-credentials)))
(define-gnutls (make-anonymous-client-credentials)
  "gnutls_anon_allocate_client_credentials" outputs
  ((object-out 'anonymous-client-credentials)))

(define (dh-setter c-name type who)
  (let ((set (gnutls-function c-name nothing (list (object type) dh-parameters))))
    (lambda (credentials dh-params)
      (set who (list credentials dh-params) (list credentials) (list dh-params))
      ;; GnuTLS keeps the pointer.
      (keep! credentials dh-params))))
(define set-anonymous-server-dh-parameters!
  (dh-setter "gnutls_anon_set_server_dh_params" 'anonymous-server-credentials
             'set-anonymous-server-dh-parameters!))
(define set-certificate-credentials-dh-parameters!
  (dh-setter "gnutls_certificate_set_dh_params" 'certificate-credentials
             'set-certificate-credentials-dh-parameters!))
(export set-anonymous-server-dh-parameters! set-certificate-credentials-dh-parameters!)

(define credentials (object 'certificate-credentials))

(define-gnutls (make-certificate-credentials)
  "gnutls_certificate_allocate_credentials" outputs
  ((object-out 'certificate-credentials)))
(define-gnutls (set-certificate-credentials-x509-key-files! cred cert-file key-file format)
  "gnutls_certificate_set_x509_key_file" success
  (credentials cred) (text cert-file) (text key-file) (x509-format format))
(define-gnutls (set-certificate-credentials-x509-system-trust! cred)
  "gnutls_certificate_set_x509_system_trust" count (credentials cred))
(define-gnutls (set-certificate-credentials-x509-trust-file! cred file format)
  "gnutls_certificate_set_x509_trust_file" count
  (credentials cred) (text file) (x509-format format))
(define-gnutls (set-certificate-credentials-x509-crl-file! cred file format)
  "gnutls_certificate_set_x509_crl_file" count
  (credentials cred) (text file) (x509-format format))
(define-gnutls (set-certificate-credentials-x509-trust-directory! cred directory format)
  "gnutls_certificate_set_x509_trust_dir" count
  (credentials cred) (text directory) (x509-format format))
(define-gnutls (set-certificate-credentials-x509-trust-data! cred data format)
  "gnutls_certificate_set_x509_trust_mem" count
  (credentials cred) (datum data) (x509-format format))
(define-gnutls (set-certificate-credentials-x509-crl-data! cred data format)
  "gnutls_certificate_set_x509_crl_mem" count
  (credentials cred) (datum data) (x509-format format))
(define-gnutls (set-certificate-credentials-x509-key-data! cred cert key format)
  "gnutls_certificate_set_x509_key_mem" success
  (credentials cred) (datum cert) (datum key) (x509-format format))
(define certificates
  (input (list '* int)
         (lambda (certs) (and (list? certs) (every x509-certificate? certs)))
         (lambda (certs)
           (list (make-c-struct (map (const uintptr_t) certs)
                                (map (compose pointer-address object-pointer) certs))
                 (length certs)))))
(define-gnutls (set-certificate-credentials-x509-keys! cred certs privkey)
  "gnutls_certificate_set_x509_key" success
  (credentials cred) (certificates certs) ((object 'x509-private-key) privkey))
(define-gnutls (set-certificate-credentials-verify-limits! cred max-bits max-depth)
  "gnutls_certificate_set_verify_limits" nothing
  (credentials cred) (integer max-bits) (integer max-depth))

(define set-verify-flags
  (gnutls-function "gnutls_certificate_set_verify_flags" nothing
                   (list credentials (flags 'certificate-verify))))
(define-public-procedure (set-certificate-credentials-verify-flags! cred . flags)
  (set-verify-flags 'set-certificate-credentials-verify-flags! (list cred flags)
                    (list cred) (list flags)))

(define (bits->enums who type bits)
  "The enums of TYPE whose bits are set in BITS."
  (let ((enums (hash-fold (lambda (bit enum enums)
                            (if (zero? (logand bit bits)) enums (cons enum enums)))
                          '() (hashq-ref enum-tables type))))
    (unless (= bits (apply logior (map enum-value enums)))
      (throw 'gnutls-error error/unimplemented-feature who))
    (sort enums (lambda (a b) (> (enum-value a) (enum-value b))))))

(define-gnutls (peer-certificate-status session)
  "gnutls_certificate_verify_peers2"
  (code-result nonzero?
               (lambda (code outs)
                 (bits->enums 'peer-certificate-status 'certificate-status (car (outs)))))
  (session session) (integer-out))

(define srp-server (object 'srp-server-credentials))
(define srp-client (object 'srp-client-credentials))
(define-gnutls (make-srp-server-credentials)
  "gnutls_srp_allocate_server_credentials" outputs ((object-out 'srp-server-credentials)))
(define-gnutls (make-srp-client-credentials)
  "gnutls_srp_allocate_client_credentials" outputs ((object-out 'srp-client-credentials)))
(define-gnutls (set-srp-server-credentials-files! cred password-file password-conf-file)
  "gnutls_srp_set_server_credentials_file" success
  (srp-server cred) (text password-file) (text password-conf-file))
(define-gnutls (set-srp-client-credentials! cred username password)
  "gnutls_srp_set_client_credentials" success
  (srp-client cred) (text username) (text password))
(define-gnutls (server-session-srp-username session)
  "gnutls_srp_server_get_username" text-result (session session))
(define-gnutls (srp-base64-encode str)
  "gnutls_srp_base64_encode" outputs (string-or-datum str) (buffer-of-text))
(define-gnutls (srp-base64-decode str)
  "gnutls_srp_base64_decode" outputs (string-or-datum str) (buffer-of-text))

(define psk-server (object 'psk-server-credentials))
(define psk-client (object 'psk-client-credentials))
(define-gnutls (make-psk-server-credentials)
  "gnutls_psk_allocate_server_credentials" outputs ((object-out 'psk-server-credentials)))
(define-gnutls (make-psk-client-credentials)
  "gnutls_psk_allocate_client_credentials" outputs ((object-out 'psk-client-credentials)))
(define-gnutls (set-psk-server-credentials-file! cred file)
  "gnutls_psk_set_server_credentials_file" success (psk-server cred) (text file))
(define-gnutls (set-psk-client-credentials! cred username key key-format)
  "gnutls_psk_set_client_credentials" success
  (psk-client cred) (text username) (datum key) ((enum 'psk-key-format) key-format))
;; guile-gnutls asks for the SRP name here, which is never there.
(define-gnutls (server-session-psk-username session)
  "gnutls_psk_server_get_username" text-result (session session))

;;; -------------------------------------------------------------- X.509

(define certificate (object 'x509-certificate))
(define x509-key (object 'x509-private-key))

(define-public-procedure (make-x509-certificate)
  ((hashq-ref makers 'x509-certificate)))
(define-gnutls (import-x509-certificate data format)
  "gnutls_x509_crt_import" outputs
  ((fresh 'x509-certificate)) (datum data) (x509-format format))
(define-gnutls (export-x509-certificate cert format)
  "gnutls_x509_crt_export" outputs (certificate cert) (x509-format format) (buffer-of-u8))
(define-gnutls (generate-x509-private-key algorithm bits flags)
  "gnutls_x509_privkey_generate" outputs
  ((fresh 'x509-private-key)) ((enum 'pk-algorithm) algorithm) (integer bits)
  ((flags 'privkey) flags))
(define-gnutls (import-x509-private-key data format)
  "gnutls_x509_privkey_import" outputs
  ((fresh 'x509-private-key)) (datum data) (x509-format format))
(define-gnutls (export-x509-private-key key format)
  "gnutls_x509_privkey_export" outputs (x509-key key) (x509-format format) (buffer-of-u8))
(define import-pkcs8
  (gnutls-function "gnutls_x509_privkey_import_pkcs8" outputs
                   (list (fresh 'x509-private-key) datum x509-format optional-text
                         (input (list unsigned-int) boolean?
                                (lambda (encrypted?) (list (if encrypted? 0 1))))))) ;GNUTLS_PKCS8_PLAIN
(define-public-procedure (pkcs8-import-x509-private-key data format #:optional pass (encrypted #t))
  (import-pkcs8 'pkcs8-import-x509-private-key (list data format pass encrypted)
                '() (list data) (list format) (list pass) (list encrypted)))

(define-gnutls (x509-certificate-dn cert)
  "gnutls_x509_crt_get_dn" outputs (certificate cert) (buffer-of-text))
(define-gnutls (x509-certificate-issuer-dn cert)
  "gnutls_x509_crt_get_issuer_dn" outputs (certificate cert) (buffer-of-text))
(define (dn-by-oid-getter c-name who)
  (let ((get (gnutls-function c-name outputs-if-available
                              (list certificate oid integer no-flags buffer-of-text))))
    (lambda* (cert oid #:optional (index 0))
      (get who (list cert oid index) (list cert) (list oid) (list index) '() '()))))
(define x509-certificate-dn-by-oid
  (dn-by-oid-getter "gnutls_x509_crt_get_dn_by_oid" 'x509-certificate-dn-by-oid))
(define x509-certificate-issuer-dn-by-oid
  (dn-by-oid-getter "gnutls_x509_crt_get_issuer_dn_by_oid" 'x509-certificate-issuer-dn-by-oid))
(export x509-certificate-dn-by-oid x509-certificate-issuer-dn-by-oid)
(define-gnutls (x509-certificate-dn-oid cert index)
  "gnutls_x509_crt_get_dn_oid" outputs-if-available
  (certificate cert) (integer index) (buffer-of-text))
(define-gnutls (x509-certificate-issuer-dn-oid cert index)
  "gnutls_x509_crt_get_issuer_dn_oid" outputs-if-available
  (certificate cert) (integer index) (buffer-of-text))
(define-gnutls (x509-certificate-matches-hostname? cert hostname)
  "gnutls_x509_crt_check_hostname" truth (certificate cert) (text hostname))
(define-gnutls (x509-certificate-signature-algorithm cert)
  "gnutls_x509_crt_get_signature_algorithm" (enum-result 'sign-algorithm) (certificate cert))
(define-gnutls (x509-certificate-public-key-algorithm cert)
  "gnutls_x509_crt_get_pk_algorithm" (enum-result 'pk-algorithm)
  (certificate cert) (integer-out))
(define-gnutls (x509-certificate-key-usage cert)
  "gnutls_x509_crt_get_key_usage"
  (make-result int
               (lambda (who code outs)
                 (cond ((zero? code) (bits->enums who 'key-usage (car (outs))))
                       ((= code (enum-value error/requested-data-not-available)) '())
                       (else (throw-error who code)))))
  (certificate cert) (integer-out) (integer-out))
(define-gnutls (set-x509-certificate-key-usage! cert flags)
  "gnutls_x509_crt_set_key_usage" success (certificate cert) ((flags 'key-usage) flags))
(define-gnutls (x509-certificate-version cert)
  "gnutls_x509_crt_get_version" count (certificate cert))
(define-gnutls (set-x509-certificate-version! cert version)
  "gnutls_x509_crt_set_version" success (certificate cert) (integer version))
(define-gnutls (x509-certificate-key-id cert)
  "gnutls_x509_crt_get_key_id" outputs (certificate cert) (no-flags) (buffer-of-u8))
(define-gnutls (x509-certificate-authority-key-id cert)
  "gnutls_x509_crt_get_authority_key_id" outputs (certificate cert) (buffer-of-u8) (null))
(define-gnutls (x509-certificate-subject-key-id cert)
  "gnutls_x509_crt_get_subject_key_id" outputs (certificate cert) (buffer-of-u8) (null))
(define-gnutls (set-x509-certificate-subject-key-id! cert id)
  "gnutls_x509_crt_set_subject_key_id" success (certificate cert) (bytes id))
(define-gnutls (x509-certificate-subject-alternative-name cert index)
  "gnutls_x509_crt_get_subject_alt_name"
  (make-result int
               (lambda (who value outs)
                 (cond ((>= value 0)
                        (let ((type (value->enum 'x509-subject-alternative-name value)))
                          (values type
                                  ;; The bytes of an address are not text.
                                  ((if (eq? type x509-subject-alternative-name/ipaddress)
                                       (lambda (bv) (pointer->string (bytevector->pointer bv)
                                                                     (bytevector-length bv)
                                                                     "ISO-8859-1"))
                                       utf8->string)
                                   (car (outs))))))
                       ((= value (enum-value error/requested-data-not-available))
                        (values #f #f))
                       (else (throw-error who value)))))
  (certificate cert) (integer index) (buffer-of-bytes) (null))
(define-gnutls (x509-certificate-fingerprint cert algo)
  "gnutls_x509_crt_get_fingerprint" outputs
  (certificate cert) ((enum 'digest) algo) (buffer-of-u8))
(define-gnutls (sign-x509-certificate! cert issuer key)
  "gnutls_x509_crt_sign" success (certificate cert) (certificate issuer) (x509-key key))

(define set-dn-by-oid
  (gnutls-function "gnutls_x509_crt_set_dn_by_oid" success
                   (list certificate oid no-flags bytes)))
(define-public-procedure (set-x509-certificate-dn-by-oid! cert oid name)
  (unless (string? name) (wrong-type 'set-x509-certificate-dn-by-oid! 3 name))
  (set-dn-by-oid 'set-x509-certificate-dn-by-oid! (list cert oid)
                 (list cert) (list oid) '() (list (string->utf8 name))))
(define-gnutls (set-x509-certificate-key! cert key)
  "gnutls_x509_crt_set_key" success (certificate cert) (x509-key key))
(define-gnutls (x509-certificate-activation-time cert)
  "gnutls_x509_crt_get_activation_time" time (certificate cert))
(define-gnutls (set-x509-certificate-activation-time! cert time)
  "gnutls_x509_crt_set_activation_time" success (certificate cert) (seconds time))
(define-gnutls (x509-certificate-expiration-time cert)
  "gnutls_x509_crt_get_expiration_time" time (certificate cert))
(define-gnutls (set-x509-certificate-expiration-time! cert time)
  "gnutls_x509_crt_set_expiration_time" success (certificate cert) (seconds time))
(define-gnutls (x509-certificate-ca-status cert)
  "gnutls_x509_crt_get_ca_status" (code-result negative? (lambda (code outs) (nonzero? code)))
  (certificate cert) (integer-out))
(define-gnutls (set-x509-certificate-ca-status! cert status)
  "gnutls_x509_crt_set_ca_status" success (certificate cert) (boolean status))
(define-gnutls (x509-certificate-serial cert)
  "gnutls_x509_crt_get_serial" outputs (certificate cert) (buffer-of-bytes))
(define-gnutls (set-x509-certificate-serial! cert serial)
  "gnutls_x509_crt_set_serial" success (certificate cert) (bytes serial))
(define print-certificate
  (gnutls-function "gnutls_x509_crt_print" outputs
                   (list certificate (enum 'certificate-print-format) datum-out)))
(define-public-procedure (x509-certificate-print cert #:optional
                                                 (format certificate-print-format/full))
  (utf8->string (print-certificate 'x509-certificate-print (list cert format)
                                   (list cert) (list format) '())))

;;; ---------------------------------------- abstract public and private keys

(define public-key (object 'public-key))
(define private-key (object 'private-key))
(define ecc-curve (enum 'ecc-curve))

(define-gnutls (import-raw-dsa-public-key p q g y)
  "gnutls_pubkey_import_dsa_raw" outputs
  ((fresh 'public-key)) (datum p) (datum q) (datum g) (datum y))
;; For EdDSA curves Y is #f.
(define-gnutls (import-raw-ecc-public-key curve x y)
  "gnutls_pubkey_import_ecc_raw" outputs
  ((fresh 'public-key)) (ecc-curve curve) (optional-datum x) (optional-datum y))
(define-gnutls (import-raw-rsa-public-key m e)
  "gnutls_pubkey_import_rsa_raw" outputs ((fresh 'public-key)) (datum m) (datum e))
(define-gnutls (import-raw-dsa-private-key p q g y x)
  "gnutls_privkey_import_dsa_raw" outputs
  ((fresh 'private-key)) (datum p) (datum q) (datum g) (optional-datum y) (datum x))
(define-gnutls (import-raw-ecc-private-key curve x y k)
  "gnutls_privkey_import_ecc_raw" outputs
  ((fresh 'private-key)) (ecc-curve curve)
  (optional-datum x) (optional-datum y) (optional-datum k))
(define-gnutls (import-raw-rsa-private-key m e d p q u e1 e2)
  "gnutls_privkey_import_rsa_raw" outputs
  ((fresh 'private-key)) (datum m) (datum e) (optional-datum d) (datum p) (datum q)
  (optional-datum u) (optional-datum e1) (optional-datum e2))
(define-gnutls (public-key-export-raw-dsa key)
  "gnutls_pubkey_export_dsa_raw2" outputs
  (public-key key) (datum-out) (datum-out) (datum-out) (datum-out) (no-flags))
(define-gnutls (public-key-export-raw-ecc key)
  "gnutls_pubkey_export_ecc_raw2" outputs
  (public-key key) ((enum-out 'ecc-curve)) (datum-out) (datum-out) (no-flags))
(define-gnutls (public-key-export-raw-rsa key)
  "gnutls_pubkey_export_rsa_raw2" outputs
  (public-key key) (datum-out) (datum-out) (no-flags))
(define-gnutls (private-key-export-raw-dsa key)
  "gnutls_privkey_export_dsa_raw2" outputs
  (private-key key) (datum-out) (datum-out) (datum-out) (datum-out) (datum-out) (no-flags))
(define-gnutls (private-key-export-raw-ecc key)
  "gnutls_privkey_export_ecc_raw2" outputs
  (private-key key) ((enum-out 'ecc-curve)) (datum-out) (datum-out) (datum-out) (no-flags))
(define-gnutls (private-key-export-raw-rsa key)
  "gnutls_privkey_export_rsa_raw2" outputs
  (private-key key) (datum-out) (datum-out) (datum-out) (datum-out)
  (datum-out) (datum-out) (datum-out) (datum-out) (no-flags))
(define-gnutls (private-key->public-key key usage)
  "gnutls_pubkey_import_privkey" outputs
  ((fresh 'public-key)) (private-key key) ((flags 'key-usage) usage) (no-flags))
(define-gnutls (public-key-export key format)
  "gnutls_pubkey_export2" outputs (public-key key) (x509-format format) (datum-out))
(define derive-secret
  (gnutls-function "gnutls_privkey_derive_secret" outputs
                   (list private-key public-key optional-datum datum-out no-flags)))
(define-public-procedure (private-key-derive-secret privkey pubkey #:optional nonce)
  (derive-secret 'private-key-derive-secret (list privkey pubkey nonce)
                 (list privkey) (list pubkey) (list nonce) '() '()))
(define-gnutls (public-key-pk-algorithm key)
  "gnutls_pubkey_get_pk_algorithm" (enum-result 'pk-algorithm) (public-key key) (integer-out))
(define-gnutls (private-key-pk-algorithm key)
  "gnutls_privkey_get_pk_algorithm" (enum-result 'pk-algorithm) (private-key key) (integer-out))
(define-gnutls (public-key-preferred-hash-algorithm key)
  "gnutls_pubkey_get_preferred_hash_algorithm" outputs
  (public-key key) ((enum-out 'digest)) (boolean-out))
(define-gnutls (generate-private-key algo bits-or-curve)
  "gnutls_privkey_generate2" outputs
  ((fresh 'private-key)) ((enum 'pk-algorithm) algo)
  ((input (list unsigned-int)
          (lambda (x) (or (exact-integer? x) ((enum-of-type 'ecc-curve) x)))
          (lambda (x)
            (list (if (enum? x)
                      (logior (ash 1 31) (enum-value x)) ;GNUTLS_CURVE_TO_BITS
                      x))))
   bits-or-curve)
  (no-flags) (null) (no-flags))
(define-gnutls (private-key-sign-data key algo data flags)
  "gnutls_privkey_sign_data2" outputs
  (private-key key) ((enum 'sign-algorithm) algo) ((flags 'privkey) flags) (datum data)
  (datum-out))
(define-gnutls (private-key-sign-hash key algo hash-data flags)
  "gnutls_privkey_sign_hash2" outputs
  (private-key key) ((enum 'sign-algorithm) algo) ((flags 'privkey) flags) (datum hash-data)
  (datum-out))
;; guile-gnutls calls gnutls_privkey_decrypt_data2 with room for as many
;; bytes as DATA has, which fails when the plain text is shorter.
(define-gnutls (private-key-decrypt-data key data)
  "gnutls_privkey_decrypt_data" outputs
  (private-key key) (no-flags) (datum data) (datum-out))
(define-gnutls (public-key-encrypt-data key data)
  "gnutls_pubkey_encrypt_data" outputs
  (public-key key) (no-flags) (datum data) (datum-out))
(define-gnutls (public-key-verify-data key algo data signature)
  "gnutls_pubkey_verify_data2" success
  (public-key key) ((enum 'sign-algorithm) algo) (no-flags) (datum data) (datum signature))
(define-gnutls (public-key-verify-hash key algo hash-data signature)
  "gnutls_pubkey_verify_hash2" success
  (public-key key) ((enum 'sign-algorithm) algo) (no-flags) (datum hash-data) (datum signature))
(define-gnutls (x509-certificate->public-key crt)
  "gnutls_pubkey_import_x509" outputs ((fresh 'public-key)) (certificate crt) (no-flags))
(define import-x509-key
  (gnutls-function "gnutls_privkey_import_x509" outputs
                   (list (fresh 'private-key) x509-key (flags 'privkey))))
(define-public-procedure (x509-private-key->private-key privkey flags)
  (import-x509-key 'x509-private-key->private-key (list privkey flags)
                   '() (list privkey) (list flags)))

;;; ------------------------------------------------------ algorithm names

(define-syntax-rule (define-lookups (name kind c-name result) ...)
  (begin (define-gnutls (name x) c-name result (kind x)) ...))
(define sign-algorithm (enum 'sign-algorithm))
(define pk-algorithm (enum 'pk-algorithm))
(define cipher-kind (enum 'cipher))

(define-lookups
  (string->pk-algorithm text "gnutls_pk_get_id" (enum-result 'pk-algorithm))
  (string->sign-algorithm text "gnutls_sign_get_id" (enum-result 'sign-algorithm))
  (string->ecc-curve text "gnutls_ecc_curve_get_id" (enum-result 'ecc-curve))
  (pk-algorithm->oid pk-algorithm "gnutls_pk_get_oid" text-result)
  (sign-algorithm->oid sign-algorithm "gnutls_sign_get_oid" text-result)
  (ecc-curve->oid ecc-curve "gnutls_ecc_curve_get_oid" text-result)
  (oid->pk-algorithm text "gnutls_oid_to_pk" (enum-result 'pk-algorithm))
  (oid->sign-algorithm text "gnutls_oid_to_sign" (enum-result 'sign-algorithm))
  (oid->ecc-curve text "gnutls_oid_to_ecc_curve" (enum-result 'ecc-curve))
  (sign-algorithm->digest-algorithm
   sign-algorithm "gnutls_sign_get_hash_algorithm" (enum-result 'digest))
  (sign-algorithm->pk-algorithm
   sign-algorithm "gnutls_sign_get_pk_algorithm" (enum-result 'pk-algorithm))
  (ecc-curve->pk-algorithm ecc-curve "gnutls_ecc_curve_get_pk" (enum-result 'pk-algorithm))
  (ecc-curve-size ecc-curve "gnutls_ecc_curve_get_size" number)
  (cipher-tag-size cipher-kind "gnutls_cipher_get_tag_size" number)
  (cipher-key-size cipher-kind "gnutls_cipher_get_key_size" number)
  (cipher-block-size cipher-kind "gnutls_cipher_get_block_size" number)
  (cipher-iv-size cipher-kind "gnutls_cipher_get_iv_size" number)
  (mac-nonce-size (enum 'mac) "gnutls_mac_get_nonce_size" number-of-bytes)
  (hmac-length (enum 'mac) "gnutls_hmac_get_len" number)
  (hash-length (enum 'digest) "gnutls_hash_get_len" number))

(define-gnutls (pk-algorithm-list) "gnutls_pk_list" (enum-list 'pk-algorithm))
(define-gnutls (sign-algorithm-list) "gnutls_sign_list" (enum-list 'sign-algorithm))
(define-gnutls (ecc-curve-list) "gnutls_ecc_curve_list" (enum-list 'ecc-curve))
(define-gnutls (pk-algorithm->sign-algorithm pk digest)
  "gnutls_pk_to_sign" (enum-result 'sign-algorithm) (pk-algorithm pk) ((enum 'digest) digest))
(define-gnutls (sign-algorithm-supports? sign pk)
  "gnutls_sign_supports_pk_algorithm" truth (sign-algorithm sign) (pk-algorithm pk))
(define-gnutls (sign-algorithm-is-secure? sign for-certs?)
  "gnutls_sign_is_secure2" truth
  (sign-algorithm sign) (boolean for-certs?)) ;GNUTLS_SIGN_FLAG_SECURE_FOR_CERTS is 1

;;; -------------------------------------------- hashes, MACs and ciphers

;; An output of as many bytes as the argument says.
(define space
  (make-kind '(*) (lambda (fail size) (make-bytevector size))
             (lambda (bv) (list (bytevector->pointer bv)))
             identity))

(define (algorithm object) (object-ref object 'algorithm))

(define-syntax-rule (define-constructor (name algorithm argument ...) c-name type kind ...)
  (begin
    (export name)
    (define name
      (let ((initialize (gnutls-function c-name outputs (list (object-out type) kind ...))))
        (define (name algorithm argument ...)
          (let ((object (initialize 'name (list algorithm argument ...)
                                    '() (list algorithm) (list argument) ...)))
            (object-set! object 'algorithm algorithm)
            object))
        name))))

(define (output-size who length-of algorithm)
  (match (length-of algorithm)
    (0 (throw 'gnutls-error error/unknown-algorithm who))
    (size size)))

(define-constructor (make-hmac algorithm key) "gnutls_hmac_init" 'hmac (enum 'mac) bytes)
(define-constructor (make-hash algorithm) "gnutls_hash_init" 'hash (enum 'digest))
(define-constructor (make-aead-cipher algorithm key)
  "gnutls_aead_cipher_init" 'aead-cipher cipher-kind datum)
(define-constructor (make-cipher algorithm key iv)
  "gnutls_cipher_init" 'cipher cipher-kind datum datum)

(define-public-procedure (hmac-algorithm hmac) (algorithm hmac))
(define-public-procedure (hash-algorithm hash) (algorithm hash))
(define-public-procedure (aead-cipher-algorithm handle) (algorithm handle))
(define-public-procedure (cipher-algorithm handle) (algorithm handle))

(define-gnutls (hmac! hmac text) "gnutls_hmac" success ((object 'hmac) hmac) (bytes text))
(define-gnutls (hash! hash text) "gnutls_hash" success ((object 'hash) hash) (bytes text))
(define-gnutls (set-hmac-nonce! hmac nonce)
  "gnutls_hmac_set_nonce" nothing ((object 'hmac) hmac) (bytes nonce))

(define (copier c-name type who)
  (let ((copy (gnutls-function c-name (make-result '* (lambda (who pointer outs) pointer))
                               (list (object type)))))
    (lambda (original)
      (let ((pointer (copy who (list original) (list original))))
        (when (null-pointer? pointer)
          (throw 'gnutls-error error/illegal-parameter who))
        (let ((object (adopt type pointer)))
          (object-set! object 'algorithm (algorithm original))
          object)))))
(define hmac-copy (copier "gnutls_hmac_copy" 'hmac 'hmac-copy))
(define hash-copy (copier "gnutls_hash_copy" 'hash 'hash-copy))
(export hmac-copy hash-copy)

;; The digest of some bytes, and the one of a state.
(define (digest-writer c-name who length-of . kinds)
  (let ((write (gnutls-function c-name outputs (append kinds (list bytes space)))))
    (lambda (algorithm . inputs)
      (apply write who (cons algorithm inputs)
             (append (map list (cons algorithm inputs))
                     (list (list (output-size who length-of algorithm))))))))
(define write-hmac
  (digest-writer "gnutls_hmac_fast" 'hmac-direct hmac-length (enum 'mac) bytes))
(define write-hash
  (digest-writer "gnutls_hash_fast" 'hash-direct hash-length (enum 'digest)))
(define-public-procedure (hmac-direct algorithm key text) (write-hmac algorithm key text))
(define-public-procedure (hash-direct algorithm text) (write-hash algorithm text))

(define (state-reader c-name who type length-of)
  (let ((read (gnutls-function c-name
                               (make-result void (lambda (who value outs) (car (outs))))
                               (list (object type) space))))
    (lambda (state)
      (read who (list state) (list state)
            (list (output-size who length-of (algorithm state)))))))
(define hmac-output (state-reader "gnutls_hmac_output" 'hmac-output 'hmac hmac-length))
(define hash-output (state-reader "gnutls_hash_output" 'hash-output 'hash hash-length))
(export hmac-output hash-output)

;; An output of at most as many bytes as the argument says, and the
;; number written.
(define space-and-size
  (make-kind '(* *)
             (lambda (fail size) (make-buffer size))
             (kind-pass buffer-of-bytes)
             (kind-take buffer-of-bytes)))
(define (aead-direction c-name who size-of)
  (let ((run (gnutls-function
              c-name outputs
              (list (object 'aead-cipher) bytes bytes size bytes space-and-size))))
    (lambda (handle nonce auth tag-size data)
      (let ((tag (if (eqv? tag-size 0) (cipher-tag-size (algorithm handle)) tag-size)))
        (run who (list handle nonce auth tag data)
             (list handle) (list nonce) (list auth) (list tag) (list data)
             (list (size-of (bytevector-length data) tag)))))))
(define aead-cipher-encrypt
  (aead-direction "gnutls_aead_cipher_encrypt" 'aead-cipher-encrypt +))
(define aead-cipher-decrypt
  (aead-direction "gnutls_aead_cipher_decrypt" 'aead-cipher-decrypt (lambda (data tag) data)))
(export aead-cipher-encrypt aead-cipher-decrypt)

(define (cipher-direction c-name who)
  (let ((run (gnutls-function c-name outputs
                              (list (object 'cipher) bytes space size))))
    (lambda (handle data)
      (let ((size (bytevector-length data)))
        (run who (list handle data) (list handle) (list data) (list size) (list size))))))
(define cipher-encrypt (cipher-direction "gnutls_cipher_encrypt2" 'cipher-encrypt))
(define cipher-decrypt (cipher-direction "gnutls_cipher_decrypt2" 'cipher-decrypt))
(export cipher-encrypt cipher-decrypt)
(define-gnutls (cipher-set-iv! handle data)
  "gnutls_cipher_set_iv" nothing ((object 'cipher) handle) (bytes data))
(define-gnutls (cipher-add-auth! handle data)
  "gnutls_cipher_add_auth" success ((object 'cipher) handle) (bytes data))
(define write-tag
  (gnutls-function "gnutls_cipher_tag" outputs
                   (list (object 'cipher) space size)))
(define-public-procedure (cipher-tag handle tag-size)
  (write-tag 'cipher-tag (list handle tag-size) (list handle) (list tag-size) (list tag-size)))

;;; ------------------------------------------------- encodings and random

(define (encoder c-name who)
  (let ((encode (gnutls-function c-name outputs (list string-or-datum datum-out))))
    (lambda (data) (utf8->string (encode who (list data) (list data) '())))))
(define hex-encode (encoder "gnutls_hex_encode2" 'hex-encode))
(define base64-encode (encoder "gnutls_base64_encode2" 'base64-encode))
(export hex-encode base64-encode)
(define-gnutls (hex-decode data) "gnutls_hex_decode2" outputs (string-or-datum data) (datum-out))
(define-gnutls (base64-decode data)
  "gnutls_base64_decode2" outputs (string-or-datum data) (datum-out))

(define random-bytes
  (gnutls-function "gnutls_rnd" outputs
                   (list (enum 'random-level) space size)))
(define-public-procedure (gnutls-random level length)
  (random-bytes 'gnutls-random (list level length) (list level) (list length) (list length)))

;;; ----------------------------------------------------------- debugging

(define log-procedure (make-atomic-box #f))
(define log-callback
  (delay (procedure->pointer
          void
          (lambda (level message)
            ((atomic-box-ref log-procedure) level (pointer->string message)))
          (list int '*))))
(define set-log-function
  (gnutls-function "gnutls_global_set_log_function" nothing (list (input '(*) pointer? list))))
(define-public-procedure (set-log-procedure! proc)
  (unless (procedure? proc) (wrong-type 'set-log-procedure! 1 proc))
  (atomic-box-set! log-procedure proc)
  (set-log-function 'set-log-procedure! '() (list (force log-callback))))
(define-gnutls (set-log-level! level) "gnutls_global_set_log_level" nothing (integer level))

;;; ------------------------------------------------------------- OpenPGP

(define-syntax-rule (define-without-openpgp name ...)
  (begin (define-public-procedure (name . arguments)
           (throw 'gnutls-error error/unimplemented-feature 'name))
         ...))
(define-without-openpgp
  import-openpgp-certificate import-openpgp-private-key openpgp-certificate-id
  openpgp-certificate-id! openpgp-certificate-fingerprint openpgp-certificate-fingerprint!
  openpgp-certificate-name openpgp-certificate-names openpgp-certificate-algorithm
  openpgp-certificate-version openpgp-certificate-usage import-openpgp-keyring
  openpgp-keyring-contains-key-id? set-certificate-credentials-openpgp-keys!)
(define-syntax-rule (define-never name ...)
  (begin (define-public-procedure (name value) #f) ...))
(define-never openpgp-certificate? openpgp-private-key? openpgp-keyring?)
