# Micro-measurements of the packed client on this host.
set -u
now() { python3 -c 'import time; print(time.time())'; }
lap() { local a b; a=$(now); "${@:2}" >/dev/null 2>&1; local rc=$?; b=$(now); python3 -c "print('MICRO %-34s %7.2fs rc=%s' % ('$1', $b-$a, $rc))"; }
B="$PSEUDOLIFE_NATIVE_TEST_BINARY"; D=$(mktemp -d)
uname -a; ls -l "$B"
lap built-version-1 "$B" version; lap built-version-2 "$B" version
for i in 1 2 3; do cp "$B" "$D/copy$i"; lap "fresh-copy$i-first" "$D/copy$i" version; lap "fresh-copy$i-second" "$D/copy$i" version; done
cp "$B" "$D/stripped"; lap strip strip -S "$D/stripped"; ls -l "$D/stripped"
lap stripped-first "$D/stripped" version; lap stripped-second "$D/stripped" version
lap gzip-6 gzip -k -6 "$D/copy1"; ls -l "$D/copy1.gz"
command -v spctl >/dev/null && spctl --status
rm -rf "$D"
