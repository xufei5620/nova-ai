#!/usr/bin/env bash
# 把 GitHub 上已经发布的一个版本和更新清单复制到一个镜像桶。R2 和 COS 都支持 S3 接口。
set -euo pipefail

# 给清单签名：通道名、换行、清单原文。程序按同样的规则核对。
sign() { # 私钥文件 通道 清单
  { printf '%s\n' "$2"; cat "$3"; } >"$work/message"
  openssl pkeyutl -sign -rawin -inkey "$1" -in "$work/message" | base64 -w0
}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

if [[ $1 == sign ]]; then
  sign "$2" "$3" "$4"
  exit
fi

tag=$1
if [[ -z $BUCKET ]]; then
  echo "没有设置 $SITE 的桶，跳过"
  exit
fi
# 新版 AWS 命令行默认加的校验头，其他家的 S3 接口不一定认。
export AWS_REQUEST_CHECKSUM_CALCULATION=when_required AWS_RESPONSE_CHECKSUM_VALIDATION=when_required
# COS 只接受桶名放在域名里的写法。
export AWS_CONFIG_FILE="$work/aws"
printf '[default]\ns3 =\n  addressing_style = virtual\n' >"$AWS_CONFIG_FILE"

(umask 077 && printf '%s\n' "$SIGNING_KEY" >"$work/key")
# 私钥和程序里的公钥不是一对时，传上去的清单谁也不认。
if [[ $(openssl pkey -in "$work/key" -pubout -outform DER | tail -c 32 | base64 -w0) != "$PUBLIC_KEY" ]]; then
  echo '::error::签名私钥和 NOVA_UPDATE_PUBLIC_KEY 不是一对'
  exit 1
fi

put() { # 文件 位置 缓存
  aws s3 cp "$1" "s3://$BUCKET/$2" --endpoint-url "$ENDPOINT" --cache-control "$3" --no-progress
}
# 从用户下载的地址读回来，确认内容一样。
check() { # 文件 位置
  curl -fsSL --retry 5 --retry-all-errors "$PUBLIC_URL/$2" | cmp - "$1"
}

# 不发布版本，只试传一份签过名的样本，确认密钥、桶和下载地址都能用。
if [[ $tag == verify-* ]]; then
  printf '{"Tag":"%s"}\n' "$tag" >"$work/verify.json"
  sign "$work/key" verify "$work/verify.json" >"$work/verify.json.sig"
  for file in verify.json verify.json.sig; do
    put "$work/$file" "$tag/$file" no-cache
    check "$work/$file" "$tag/$file"
  done
  echo "$SITE 试传成功：$PUBLIC_URL/$tag/verify.json"
  exit
fi

gh release download "$tag" --dir "$work/files"
gh release download feed --pattern 'releases.*.json' --dir "$work/feed"
for file in "$work"/files/*; do
  put "$file" "$tag/$(basename "$file")" 'public, max-age=31536000, immutable'
  check "$file" "$tag/$(basename "$file")"
done
# 正式版的安装包另有一个不变的地址，给下载页用。
if [[ $tag != *-* ]]; then
  put "$work/files/nova-ai-setup.exe" nova-ai-setup.exe no-cache
fi
# 安装包都能下载了再换清单，程序看到新版本时一定下载得到。
for feed in "$work"/feed/*.json; do
  name=$(basename "$feed")
  channel=${name#releases.}
  sign "$work/key" "${channel%.json}" "$feed" >"$feed.sig"
  put "$feed.sig" "feed/$name.sig" no-cache
  put "$feed" "feed/$name" no-cache
  check "$feed.sig" "feed/$name.sig"
  check "$feed" "feed/$name"
done
