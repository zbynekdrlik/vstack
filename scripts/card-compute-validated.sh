#!/usr/bin/env bash
# The tests of card-compute, and of card-encode's map (vstack#249), which computes the same way, under
# Vulkan's validation layer (vstack#194). The software Vulkan forgives a
# missing barrier, a wrong layout and a feature that was not turned on. The layer names each of them,
# but only prints it: the tests pass all the same, and this script reads what was printed.
#
# It takes the layer the loader finds. That of Ubuntu 24.04 (`vulkan-validationlayers` 1.3.275), which CI
# has, misses a barrier between two shaders; a newer one is taken with VK_LAYER_PATH and
# LD_LIBRARY_PATH, see .claude/rules/card-compute.md.
set -euo pipefail

# Two tests break a rule on purpose, once each: `two_writes_without_a_barrier_between_them` and
# `a_card_is_asked_for_every_wanted_feature`. Hearing exactly this proves that the layer is there and
# looks for missing barriers, and that it has found no other fault.
expected="1 SYNC-HAZARD-WRITE-AFTER-WRITE
1 VUID-VkPhysicalDeviceMeshShaderFeaturesEXT-primitiveFragmentShadingRateMeshShader-07033"

out="$(mktemp)"
trap 'rm -f "$out"' EXIT
# The first two names are for layers of 2024 and before, the others for later ones.
if ! VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation \
  VK_LAYER_ENABLES=VK_VALIDATION_FEATURE_ENABLE_SYNCHRONIZATION_VALIDATION_EXT \
  VK_LAYER_VALIDATE_SYNC=1 VK_LAYER_SYNCVAL_SHADER_ACCESSES_HEURISTIC=1 \
  cargo nextest run --locked -p card-compute -p card-encode --features card-encode/vulkan \
    -E '(package(card-compute) & binary(it)) | (package(card-encode) & test(vulkan::map::))' \
    --success-output immediate >"$out" 2>&1; then
  cat "$out"
  exit 1
fi

said="$(sed -nE 's/.*Validation Error: \[ ([^] ]+) \].*/\1/p' "$out" | LC_ALL=C sort | uniq -c | sed -E 's/^ +//')"
if [ "$said" != "$expected" ]; then
  cat "$out"
  printf 'The layer said:\n%s\nand should say only this:\n%s\n' "$said" "$expected"
  echo "::error::the validation layer found faults, or not those that are there on purpose (is it installed?)"
  exit 1
fi
# the test program's own line: nextest's has colours in CI
if ! grep -qE '^ *test vulkan::map::.* ok$' "$out"; then
  cat "$out"
  echo "::error::none of card-encode's tests of the map ran: has the module another name?"
  exit 1
fi
grep -F Summary "$out"
echo "the validation layer found nothing but the two faults that are there on purpose"
