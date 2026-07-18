#!/usr/bin/env bash
set -euo pipefail

artifact_dir="${1:-target/obs-browser-acceptance}"
for command in magick cmp; do
    command -v "$command" >/dev/null || {
        echo "$command is required to check Browser Source captures" >&2
        exit 1
    }
done

required=(
    unfiltered.png filtered.png filtered-next.png passthrough.png
    preset-vhs.png preset-broadcast.png preset-composite.png preset-custom.png
    resized.png readded.png after-scene-switch.png
)
for name in "${required[@]}"; do
    [[ -s "$artifact_dir/$name" ]] || {
        echo "missing capture: $artifact_dir/$name" >&2
        exit 1
    }
done

scratch_dir="$(mktemp -d)"
cleanup() {
    rm -rf "$scratch_dir"
}
trap cleanup EXIT

# The animated counter occupies the first 80 rows. Everything below it is
# deliberately static, so zero intensity must match exactly there.
for name in unfiltered filtered passthrough; do
    magick "$artifact_dir/$name.png" -crop 640x400+0+80 +repage "$scratch_dir/$name.png"
done

if magick compare -metric AE "$scratch_dir/unfiltered.png" "$scratch_dir/filtered.png" null: \
    2>"$scratch_dir/filtered-ae"; then
    echo "intensity 1 did not change the static Browser Source pixels" >&2
    exit 1
fi

if ! magick compare -metric AE "$scratch_dir/unfiltered.png" "$scratch_dir/passthrough.png" null: \
    2>"$scratch_dir/passthrough-ae"; then
    echo "intensity 0 is not an exact static-region passthrough: $(<"$scratch_dir/passthrough-ae")" >&2
    exit 1
fi

magick "$scratch_dir/unfiltered.png" -alpha extract "$scratch_dir/unfiltered-alpha.png"
magick "$scratch_dir/filtered.png" -alpha extract "$scratch_dir/filtered-alpha.png"
if ! magick compare -metric AE "$scratch_dir/unfiltered-alpha.png" "$scratch_dir/filtered-alpha.png" null: \
    2>"$scratch_dir/alpha-ae"; then
    echo "the filter changed Browser Source alpha: $(<"$scratch_dir/alpha-ae")" >&2
    exit 1
fi

cmp -s "$artifact_dir/filtered.png" "$artifact_dir/filtered-next.png" && {
    echo "filtered Browser Source captures are identical; animation did not advance" >&2
    exit 1
}

[[ "$(magick identify -format '%wx%h' "$artifact_dir/resized.png")" == "800x450" ]] || {
    echo "resized capture is not 800x450" >&2
    exit 1
}

for name in filtered resized readded after-scene-switch; do
    mean="$(magick "$artifact_dir/$name.png" -alpha off -format '%[fx:mean]' info:)"
    awk -v mean="$mean" 'BEGIN { exit !(mean > 0.01) }' || {
        echo "$name is blank or black" >&2
        exit 1
    }
done

echo "Browser Source captures passed (RGB changed, zero passthrough exact, alpha exact, lifecycle frames visible)."
