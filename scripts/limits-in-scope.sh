#!/usr/bin/env bash
# Checks the cgroup v2 limits this crate reads against limits systemd has set: runs examples/limits in a scope
# below a slice, each with its own memory.high, memory.swap.max and cpuset, and compares what it prints.
#   cargo build --release --example limits && scripts/limits-in-scope.sh target/release/examples/limits
# Needs a cgroup v2 host with systemd, sudo and two cores. Leaves no unit behind.
set -euo pipefail

limits=$(realpath "${1:?usage: limits-in-scope.sh <the limits example binary>}")
kind=$(stat -fc %T /sys/fs/cgroup)
if [[ "$kind" != cgroup2fs ]]; then
  echo "/sys/fs/cgroup is $kind, not cgroup2fs: nothing was checked" >&2
  exit 1
fi

name="kaehost$$"
slice="$name.slice"
trap 'sudo systemctl stop "$slice" && sudo systemctl revert "$slice"' EXIT

# run <scope> <property>...: what `limits` prints in that scope of the slice.
run() {
  local unit=$1 property args=()
  shift
  for property in "$@"; do args+=(-p "$property"); done
  sudo systemd-run --quiet --scope --slice="$slice" --unit="$unit" "${args[@]}" "$limits"
}

# expect <output> <regex>: a line of the output matches it.
expect() {
  grep -qE "$2" <<<"$1" || { echo "no line matches: $2" >&2; exit 1; }
}

sudo systemctl set-property --runtime "$slice" MemoryHigh=1G MemorySwapMax=512M AllowedCPUs=1

echo "== the scope's limits are the smaller ones; its cpuset asks for a core the slice doesn't have"
out=$(run "$name-tight" MemoryHigh=512M MemorySwapMax=256M AllowedCPUs=0-1)
echo "$out"
scope="/$slice/$name-tight.scope"
# Just started, it uses a few MiB: nearly all of the limit is left.
expect "$out" "^memory_high: high=512 current=[0-9]+ available=(5[01][0-9]|49[0-9]) \(MiB\) set by $scope, whole_path=true$"
expect "$out" "^swap_limit: max=256 current=0 available=256 \(MiB\) set by $scope, whole_path=true$"
expect "$out" "^cpuset: 1 cores \[1\] read from $scope, whole_path=true$"
expect "$out" "^memory_limit: none, whole_path=true$"

echo "== the slice's limits are the smaller ones"
out=$(run "$name-loose" MemoryHigh=2G MemorySwapMax=1G)
echo "$out"
expect "$out" "^memory_high: high=1024 current=[0-9]+ available=(10[0-2][0-9]) \(MiB\) set by /$slice, whole_path=true$"
expect "$out" "^swap_limit: max=512 current=0 available=512 \(MiB\) set by /$slice, whole_path=true$"
expect "$out" "^cpuset: 1 cores \[1\] read from /$slice(/$name-loose\.scope)?, whole_path=true$"
