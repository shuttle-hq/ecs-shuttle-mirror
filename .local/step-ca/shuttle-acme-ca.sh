#!/bin/bash
set -eo pipefail

STEP_PATH="$(step path)"

RSA_ROOT_CA_TPL=$(cat <<-'EOF'
  {
    "subject": {{ toJson .Subject }},
    "issuer": {{ toJson .Subject }},
    "keyUsage": ["certSign", "crlSign"],
    "basicConstraints": {
      "isCA": true,
      "maxPathLen": 1
    }
    {{- if typeIs "*rsa.PublicKey" .Insecure.CR.PublicKey }}
      , "signatureAlgorithm": "SHA256-RSAPSS"
    {{- end }}
  }
EOF
)

RSA_INTERMEDIATE_CA_TPL=$(cat <<-'EOF'
  {
    "subject": {{ toJson .Subject }},
    "issuer": {{ toJson .Subject }},
    "keyUsage": ["certSign", "crlSign"],
    "basicConstraints": {
      "isCA": true,
      "maxPathLen": 0
    }
    {{- if typeIs "*rsa.PublicKey" .Insecure.CR.PublicKey }}
      , "signatureAlgorithm": "SHA256-RSAPSS"
    {{- end }}
  }
EOF
)

if [[ ! -f "${STEP_PATH}/config/ca.json" ]]; then

  bash /entrypoint.sh echo -e '\nCreating required template for RSA root certificate ...'

  echo "${RSA_ROOT_CA_TPL}" > "${STEP_PATH}/templates/rsa_root_ca.tpl"

  if [[ "$(cat "${STEP_PATH}/templates/rsa_root_ca.tpl")" != "${RSA_ROOT_CA_TPL}" ]]; then
    echo "Failed to create required template for RSA root certificate!"
    exit 1
  fi

  echo 'Creating required template for RSA intermediate certificate ...'

  echo "${RSA_INTERMEDIATE_CA_TPL}" > "${STEP_PATH}/templates/rsa_intermediate_ca.tpl"

  if [[ "$(cat "${STEP_PATH}/templates/rsa_intermediate_ca.tpl")" != "${RSA_INTERMEDIATE_CA_TPL}" ]]; then
    echo "Failed to create required template for RSA intermediate certificate!"
    exit 2
  fi

  echo 'Regenerating root CA certificate as Shuttle-compatible RSA cert ...'

  step certificate create \
      --force \
      --insecure \
      --no-password \
      --kty='RSA' \
      --size=3072 \
      --not-after='87660h'\
      --template="${STEP_PATH}/templates/rsa_root_ca.tpl" \
      "Shuttle Local ACME CA" \
      "${STEP_PATH}/certs/root_ca.crt" \
      "${STEP_PATH}/secrets/root_ca_key" \
  > /dev/null 2>&1 || exit 3

  echo 'Regenerating intermediate CA certificate as Shuttle-compatible RSA cert ...'

  echo 'Replacing incorrect root and intermediate CA password file(s) ...'

  rm secrets/password
  touch secrets/password

  step certificate create \
      --force \
      --insecure \
      --no-password \
      --kty='RSA' \
      --size=3072 \
      --not-after='87660h' \
      --ca="${STEP_PATH}/certs/root_ca.crt" \
      --ca-key="${STEP_PATH}/secrets/root_ca_key" \
      --template="${STEP_PATH}/templates/rsa_intermediate_ca.tpl" \
      "Shuttle Local ACME Intermediate CA" \
      "${STEP_PATH}/certs/intermediate_ca.crt" \
      "${STEP_PATH}/secrets/intermediate_ca_key" \
  > /dev/null 2>&1 || exit 4

  echo "Generating wildcard certificate for '*.local.shuttle.app' ..."

  step certificate create \
      --force \
      --bundle \
      --subtle \
      --insecure \
      --no-password \
      --kty='RSA' \
      --size=3072 \
      --profile='leaf' \
      --not-after='87660h' \
      --san='local.shuttle.app' \
      --san='*.local.shuttle.app' \
      --ca="${STEP_PATH}/certs/root_ca.crt" \
      --ca-key="${STEP_PATH}/secrets/root_ca_key" \
      "*.local.shuttle.app" \
      "${STEP_PATH}/certs/wildcard.local.shuttle.app.crt" \
      "${STEP_PATH}/secrets/wildcard_local_shuttle_app_key" \
  > /dev/null 2>&1 || exit 5
fi

if [[ -f "${STEP_PATH}/certs/root_ca.crt" ]]; then
  echo "Adding Shuttle ACME root CA certificate to local CA bundle ..."
  sudo step certificate install --all "${STEP_PATH}/certs/root_ca.crt" > /dev/null 2>&1 || exit 6
  rm -f "${STEP_PATH}/certs/ca-bundle.crt"
fi

if [[ ! -f "${STEP_PATH}/certs/ca-bundle.crt" ]]; then
  echo "Exporting updated CA bundle to: ${STEP_PATH}/certs/ca-bundle.crt"
  cp /etc/ssl/certs/ca-certificates.crt "${STEP_PATH}/certs/ca-bundle.crt" || exit 7
fi

exec bash /entrypoint.sh /usr/local/bin/step-ca --password-file "${PWDPATH}" "${CONFIGPATH}"
