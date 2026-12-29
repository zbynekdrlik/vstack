#!/usr/bin/env bash
# card-compute's tests under Vulkan's validation layer (vstack#194). The software Vulkan forgives a
# missing barrier, a wrong layout and a feature that was not turned on. The layer names each of them,
# but only prints it: the tests pass all the same, and this script reads what was printed.
#
# It takes the layer the loader finds (Ubuntu's `vulkan-validationlayers`); another one with
# VK_LAYER_PATH and LD_LIBRARY_PATH, see .claude/rules/card-compute.md.
set -euo pipefail

# One test breaks this rule on purpose, so this message proves that the layer is there.
expected=VUID-VkPhysicalDeviceMeshShaderFeaturesEXT-primitiveFragmentShadingRateMeshShader-07033

out="$(mktemp)"
trap 'rm -f "$out"' EXIT
# The first two names are for layers of 2024 and before, the others for later ones.
if ! VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation \
  VK_LAYER_ENABLES=VK_VALIDATION_FEATURE_ENABLE_SYNCHRONIZATION_VALIDATION_EXT \
  VK_LAYER_VALIDATE_SYNC=1 VK_LAYER_SYNCVAL_SHADER_ACCESSES_HEURISTIC=1 \
  cargo nextest run --locked -p card-compute --test it --success-output immediate >"$out" 2>&1; then
  cat "$out"
  exit 1
fi

said="$(grep -oE 'Validation Error: \[ [^]]+ \]' "$out" | sort | uniq -c || true)"
echo "$said"
if ! grep -qF "$expected" <<<"$said"; then
  echo "::error::the validation layer said nothing at all: is it installed?"
  exit 1
fi
if grep -vF "$expected" <<<"$said" >/dev/null; then
  cat "$out"
  echo "::error::the validation layer found faults, see above"
  exit 1
fi
grep -F Summary "$out"
echo "the validation layer found nothing"
