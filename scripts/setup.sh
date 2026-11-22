#!/usr/bin/env bash
# 把 Cargo.toml 里的 SDK path 改成你的 Canopus 检出位置。
#
#   ./scripts/setup.sh /path/to/canopus
#   ./scripts/setup.sh ../canopus          # 与本项目同级（默认）
#
# 只改一处文件（Cargo.toml），可重复运行。

set -euo pipefail

PROJECT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CANOPUS="${1:-../canopus}"

if [ ! -d "$CANOPUS" ]; then
  echo "error: $CANOPUS 不存在" >&2
  echo "用法: $0 /path/to/canopus" >&2
  exit 1
fi
CANOPUS="$(cd "$CANOPUS" && pwd)"

missing=0
for crate in canopus-abi canopus-runtime canopus-target-private canopus-target-generated; do
  if [ ! -d "$CANOPUS/sdk/rust/$crate" ]; then
    echo "error: 缺 $CANOPUS/sdk/rust/$crate" >&2
    missing=1
  fi
done
[ "$missing" -eq 0 ] || { echo "这不是完整的 Canopus 检出。" >&2; exit 1; }

python3 - "$PROJECT_DIR/Cargo.toml" "$CANOPUS" <<'PY'
import re, sys
path, root = sys.argv[1], sys.argv[2]
src = open(path, encoding="utf-8").read()
# 只改 sdk/rust/ 之前的那段，保留 crate 名
new, n = re.subn(r'path = "[^"]*?(?=/sdk/rust/)', 'path = "' + root, src)
if n == 0:
    sys.exit("Cargo.toml 里没找到 sdk/rust 依赖，格式可能变了")
open(path, "w", encoding="utf-8").write(new)
print(f"updated {n} dependency path(s) -> {root}")
PY

echo
echo "SDK 路径已指向: $CANOPUS"
echo
echo "下一步:"
if [ -x "$CANOPUS/target/release/canopus" ]; then
  echo "  CANOPUS_ROOT=$CANOPUS $CANOPUS/target/release/canopus build"
else
  echo "  1) 构建 CLI:  cd $CANOPUS && cargo build --release -p canopus-cli"
  echo "  2) 构建模块:  cd $PROJECT_DIR && CANOPUS_ROOT=$CANOPUS $CANOPUS/target/release/canopus build"
fi
echo
echo "注意: 版本号三处同步（Cargo.toml / Canopus.toml / src/lib.rs 的 MODULE_VERSION）。"
