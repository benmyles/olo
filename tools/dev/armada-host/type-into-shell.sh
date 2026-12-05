#!/bin/sh
# Types 30 lines, a key at a time (30 ms apart), then `exit`: what a fast typist's keys
# are to a shell. For telling a shell's own faults from a terminal's:
#
#   tools/dev/armada-host/type-into-shell.sh \
#     | podman exec -i -t HOST runuser -u olo-agent-armada -- /usr/local/bin/brush -l > out.txt
#
# brush 0.5.0 echoes one of a line's letters a second time, after its Enter, about once in
# thirty lines ("0z14-0123…"): with no Olo program between (2026-12-04; docs/TODO.md).
sleep 1.5
i=1
while [ $i -le 30 ]; do
  line="echo z$i-0123456789abcdefghijklmnopqrstuvwxyz-end"
  n=1
  len=${#line}
  while [ $n -le $len ]; do
    printf '%s' "$(printf '%s' "$line" | cut -c$n)"
    sleep 0.03
    n=$((n+1))
  done
  printf '\r'
  sleep 0.5
  i=$((i+1))
done
printf 'exit\r'
sleep 0.5
