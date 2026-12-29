# Sourced by both standalone startup and `neoism-agent setup` under sh -e.
credential_error() { printf 'standalone: %s\n' "$1" >&2; exit 1; }
[ -z "${NEOISM_AGENT_TOKEN+x}" ] || credential_error 'use NEOISM_INSTANCE_PASSWORD instead of NEOISM_AGENT_TOKEN'
if [ -f /var/lib/neoism/state/instance-token ]; then
    IFS= read -r NEOISM_AGENT_TOKEN < /var/lib/neoism/state/instance-token || credential_error 'invalid stored credential'
    case $NEOISM_AGENT_TOKEN in *[!0-9A-F]*) credential_error 'invalid stored credential' ;; esac
else
case ${NEOISM_INSTANCE_PASSWORD-} in
    *[![:space:]]*) ;;
    *) credential_error 'set NEOISM_INSTANCE_PASSWORD for standalone mode' ;;
esac
# Match Rune's instance_credential: PBKDF2-SHA256, salt Neoism01, 32 bytes.
keys=$(/usr/bin/openssl enc -aes-256-cbc -P -pbkdf2 -iter 600000 -md sha256 -S 4e656f69736d3031 -pass env:NEOISM_INSTANCE_PASSWORD) || credential_error 'password derivation failed'
key=${keys#*key=}
NEOISM_AGENT_TOKEN=${key%%[[:space:]]*}
fi
[ "${#NEOISM_AGENT_TOKEN}" -eq 64 ] || credential_error 'invalid derived credential'
export NEOISM_AGENT_TOKEN
unset NEOISM_INSTANCE_PASSWORD keys key