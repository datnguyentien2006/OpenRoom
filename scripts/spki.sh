#!/usr/bin/env bash
# Print the base64 SHA-256 of a certificate's SubjectPublicKeyInfo — the value
# Chrome's --ignore-certificate-errors-spki-list accepts (ADR-0012).
set -euo pipefail
cert="${1:?usage: spki.sh <cert.pem>}"
tmp="$(mktemp)"
trap 'rm -f "$tmp"' EXIT
openssl x509 -in "$cert" -noout -pubkey | openssl pkey -pubin -outform DER -out "$tmp"
openssl dgst -sha256 -binary "$tmp" | base64