#!/bin/sh
# Local ephemeral test; no published ports, credentials or host workspace.
set -eu
image=${1:-neoism-agent-worker:local}
export NEOISM_INSTANCE_PASSWORD='test password !'

reject() {
    result=$(docker run --rm --network none "$@" "$image" 2>&1) && exit 1
    case $result in
        *"$expected"*) ;;
        *) printf '%s\n' "$result" >&2; exit 1 ;;
    esac
}
expected='controller must supply a bootstrap' reject
expected='set NEOISM_INSTANCE_PASSWORD' reject -e NEOISM_AGENT_MODE=standalone
expected='rejects worker configuration' reject -e NEOISM_AGENT_MODE=standalone -e NEOISM_INSTANCE_PASSWORD -e NEOISM_AGENT_WORKER_BOOTSTRAP=/missing

id=$(docker run -d --network none --read-only --cap-drop ALL --security-opt no-new-privileges \
    --tmpfs /tmp -v /workspace -v /var/lib/neoism -e NEOISM_AGENT_MODE=standalone -e NEOISM_INSTANCE_PASSWORD "$image")
trap 'docker rm -fv "$id" >/dev/null' EXIT
docker exec "$id" neoism-agent setup --help >/dev/null
reject_setup() {
    result=$(docker exec -e "$1" "$id" neoism-agent setup 2>&1) && exit 1
    case $result in *"$2"*) ;; *) exit 1 ;; esac
}
reject_setup NEOISM_AGENT_MODE=worker 'only available in standalone mode'
reject_setup NEOISM_AGENT_TOKEN=wrong 'instead of NEOISM_AGENT_TOKEN'
docker exec "$id" sh -ec '
    base=http://127.0.0.1:4096/v2
    curl -fsS --retry 10 --retry-connrefused --retry-delay 1 "$base/health"
    worker-healthcheck
    url="$base/sessions?directory=/workspace"
    status() { curl -sS -o /dev/null -w "%{http_code}" "$@" "$url"; }
    missing=$(status)
    wrong=$(status -H "Authorization: Bearer wrong")
    . /opt/neoism/setup-tui/credential.sh
    test -z "${NEOISM_INSTANCE_PASSWORD+x}"
    test "$NEOISM_AGENT_TOKEN" = 71FAB8C8D07A16BB975319FC4095430BE3BB6A095F90F7937C911DB8EF5FA10B
    valid=$(printf "Authorization: Bearer %s\n" "$NEOISM_AGENT_TOKEN" | status -H @-)
    printf "\nsessions: missing=%s wrong=%s valid=%s\n" "$missing" "$wrong" "$valid"
    test "$missing:$wrong:$valid" = 401:401:200
' || { docker logs "$id"; exit 1; }