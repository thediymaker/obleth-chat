# Chat's browser: one headless Chromium per person, driven by Chat over the DevTools
# protocol. Fonts cover Latin, CJK and emoji so pages and screenshots read right.
# The same base as the workspace image, so nodes share its layers.
FROM node:26-trixie-slim@sha256:a74d637856659a6f5bb7e8e815a0c9c0be1901711ae0d0279c1e8a53e8d0c27e

RUN apt-get update \
    && apt-get install --yes --no-install-recommends chromium ca-certificates curl socat tini \
       fonts-liberation fonts-noto-core fonts-noto-cjk fonts-noto-color-emoji \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /profile \
    && chown node:node /profile
COPY --chmod=755 deploy/browser/start.sh /usr/local/bin/start-browser
USER node
ENV HOME=/tmp/home
EXPOSE 9222
ENTRYPOINT ["tini", "--", "/usr/local/bin/start-browser"]
