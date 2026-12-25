#!/bin/sh
# Info: (20261219 - Luphia) 產生 caloud.tw 形象頁與使用手冊的 compose（App「caloud-tw-site」，綁定 caloud.tw 與 www.caloud.tw）。
# Info: (20261219 - Luphia) 頁面與 nginx 設定壓縮後放進環境變數，容器啟動時寫出；不需要建置映像，也不掛主機路徑。
# Info: (20261219 - Luphia)   sh deploy/site/compose.sh > /tmp/site-compose.yml   # 再以 update_app／管理介面更新 compose 並重新部署
set -eu
dir=$(dirname "$0")
enc() { gzip -9c "$1" | base64 | tr -d '\n'; }
cat <<YAML
# Info: (20261219 - Luphia) caloud.tw 形象頁：原始檔在 Caloud 儲存庫 deploy/site/（index.html、guide.html、nginx.conf）
services:
  web:
    image: nginx:1.27-alpine
    environment:
      PAGE_GZ_B64: "$(enc "$dir/index.html")"
      GUIDE_GZ_B64: "$(enc "$dir/guide.html")"
      ICON_GZ_B64: "$(enc "$dir/../../web/ds/favicon.ico")"
      CONF_GZ_B64: "$(enc "$dir/nginx.conf")"
    command: ["sh", "-c", "echo \\"\$\$PAGE_GZ_B64\\" | base64 -d | gunzip > /usr/share/nginx/html/index.html && echo \\"\$\$GUIDE_GZ_B64\\" | base64 -d | gunzip > /usr/share/nginx/html/guide.html && echo \\"\$\$CONF_GZ_B64\\" | base64 -d | gunzip > /etc/nginx/conf.d/default.conf && echo \"\$\$ICON_GZ_B64\" | base64 -d | gunzip > /usr/share/nginx/html/favicon.ico && exec nginx -g 'daemon off;'"]
YAML
