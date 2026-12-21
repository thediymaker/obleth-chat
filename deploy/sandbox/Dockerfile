# Workspace image for Chat's Kubernetes sandboxes: Node.js 26 LTS, Python 3.13 with a data
# science stack, uv, Jupyter and web frameworks, Rust, Go, C/C++ build tools and git,
# plus Vite and Next.js starters with dependencies installed so a site can start offline.
# TeX Live builds a project's papers with latexmk, with nothing to fetch at build time.
# unzip, tar, xz and bzip2 unpack the archives people attach to a chat.
FROM node:26-trixie-slim@sha256:a74d637856659a6f5bb7e8e815a0c9c0be1901711ae0d0279c1e8a53e8d0c27e

RUN apt-get update \
    && apt-get install --yes --no-install-recommends build-essential bzip2 ca-certificates curl fontconfig git gpg perl procps python3 python3-pip python3-venv unzip xz-utils \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /opt/templates /workspace \
    && chown node:node /opt/templates /workspace \
    && python3 -m venv /opt/python \
    && /opt/python/bin/pip install --no-cache-dir numpy==2.5.5 pandas==3.1.2 matplotlib==3.11.2 \
       scipy==1.18.1 scikit-learn==1.10.0 pytest==9.2.0 uv==0.14.0 jupyterlab==4.7.0 \
       flask==3.1.3 fastapi==0.168.4 uvicorn==0.58.0

# TeX Live 2026, for the image's architecture, from the TeX Live repository as it was
# on 2026-12-01 (TUG's dated tlnet archive; any mirror of that day serves the same).
# The installer is pinned by its checksum and the package list by the checksum of the
# repository's database, whose signature install-tl and tlmgr check with the TeX Live
# key before any package, each checked against the database, is installed. Papers get
# LaTeX with the recommended and extra packages, publishers' classes, maths and
# science, bibliographies (BibTeX, biblatex and biber), pictures, the recommended
# fonts and the few others common classes load, XeTeX and LuaTeX, latexmk and the
# hyphenation of the major European languages; no documentation and no sources.
# Shell escape is off for the whole installation. The publishers' classes are the
# packages of collection-publishers but yb-book, a book template that depends on all
# of collection-fontsextra (2 GB). The programs are linked into /usr/local/bin,
# fontconfig finds TeX Live's fonts for XeLaTeX, and LuaLaTeX's font list and Latin
# Modern are cached here, since a build's own home goes with it.
ARG TARGETARCH
ARG TEXLIVE_REPOSITORY=https://texlive.info/tlnet-archive/2026/12/01/tlnet
RUN case "${TARGETARCH:-amd64}" in \
      amd64) tl_arch=x86_64-linux ;; \
      arm64) tl_arch=aarch64-linux ;; \
      *) echo "unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac \
    && mkdir /tmp/install-tl && cd /tmp/install-tl \
    && curl -fsSLo install-tl-unx.tar.gz "$TEXLIVE_REPOSITORY/install-tl-unx.tar.gz" \
    && echo "7389704fc92909ca4f767ab636c856eae22d2f2fbc6f57d8d2324252f79f4b4d  install-tl-unx.tar.gz" | sha256sum -c - \
    && curl -fsSLo texlive.tlpdb.sha512 "$TEXLIVE_REPOSITORY/tlpkg/texlive.tlpdb.sha512" \
    && echo "36fa9f38a8ae9b98841383dd1ae6d37498925d295757bf119668062077f4fc3b4ea70c9c7666c0086b1b133aaeb281ddae7dfe15b471160d43df54c7e53b5681  texlive.tlpdb" | cmp - texlive.tlpdb.sha512 \
    && tar -xzf install-tl-unx.tar.gz --strip-components=1 \
    && printf '%s\n' "selected_scheme scheme-custom" "binary_${tl_arch} 1" \
         "TEXDIR /usr/local/texlive/2026" "TEXMFLOCAL /usr/local/texlive/texmf-local" \
         "TEXMFSYSVAR /usr/local/texlive/2026/texmf-var" "TEXMFSYSCONFIG /usr/local/texlive/2026/texmf-config" \
         "TEXMFHOME ~/texmf" "TEXMFVAR ~/.texlive2026/texmf-var" "TEXMFCONFIG ~/.texlive2026/texmf-config" \
         collection-basic collection-latex collection-latexrecommended collection-latexextra \
         collection-mathscience collection-bibtexextra collection-pictures collection-fontsrecommended \
         collection-xetex collection-luatex collection-langenglish collection-langeuropean \
         collection-langfrench collection-langgerman collection-langitalian collection-langspanish \
         collection-langportuguese collection-langpolish collection-langczechslovak collection-langcyrillic \
         "instopt_adjustpath 1" "instopt_adjustrepo 0" "instopt_letter 0" "instopt_portable 0" \
         "instopt_write18_restricted 0" "tlpdbopt_autobackup 0" "tlpdbopt_create_formats 1" \
         "tlpdbopt_generate_updmap 0" "tlpdbopt_install_docfiles 0" "tlpdbopt_install_srcfiles 0" \
         "tlpdbopt_post_code 1" "tlpdbopt_sys_bin /usr/local/bin" \
       | sed 's/^collection-.*/& 1/' > texlive.profile \
    && if ! ./install-tl -profile texlive.profile -repository "$TEXLIVE_REPOSITORY" -verify-downloads > install.log 2>&1; \
       then tail -n 40 install.log; exit 1; fi \
    && grep -q "^Installing TeX Live 2026 from: .* (verified)$" install.log \
    && export PATH="/usr/local/texlive/2026/bin/${tl_arch}:$PATH" \
    && publishers=$(tlmgr info --data depends collection-publishers | tr ':' '\n' | grep -vx yb-book) \
    && [ "$(echo "$publishers" | wc -l)" -gt 300 ] \
    && if ! tlmgr install $publishers latexmk libertine inconsolata newtx newtxtt newpx \
         libertinus libertinus-fonts libertinus-otf libertinus-type1 stix2-otf stix2-type1 fontawesome5 \
         hyphen-greek babel-greek greek-fontenc > tlmgr.log 2>&1; \
       then tail -n 40 tlmgr.log; exit 1; fi \
    && grep -q "^tlmgr: package repository .* (verified)$" tlmgr.log \
    && ! grep -qx "name collection-fontsextra" /usr/local/texlive/2026/tlpkg/texlive.tlpdb \
    && cp /usr/local/texlive/2026/texmf-var/fonts/conf/texlive-fontconfig.conf /etc/fonts/conf.d/09-texlive.conf \
    && fc-cache -s \
    && luaotfload-tool -u \
    && printf '%s\n' '\documentclass{article}' '\begin{document}' 'Text.' '\end{document}' > warm.tex \
    && lualatex -interaction=nonstopmode warm.tex > /dev/null \
    && rm -rf /tmp/install-tl /usr/local/texlive/2026/install-tl.log /usr/local/texlive/2026/tlpkg/backups \
    && cd / && latexmk -v && pdflatex --version && xelatex --version && biber --version \
    && kpsewhich -var-value shell_escape | grep -qx 0

# Rust and Go, for the image's architecture. The toolchains and Cargo's registry cache
# belong to the workspace user.
ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo GOTOOLCHAIN=local
RUN case "${TARGETARCH:-amd64}" in \
      amd64) rust=x86_64 rust_sum=dd881cd289f588cae10e098b675fe77e2dc66cba7246a2ef2381f33a0f363c13 \
             go_sum=174b28eaedab04ef98bf14ee72d24122d14f66fcde618c76028b61d9f88fff91 ;; \
      arm64) rust=aarch64 rust_sum=62688ed6e38d7331725d3d7d6029811188350be85d74f07f6edf22929a8a9125 \
             go_sum=6646f0fca41f88090aef3ebbfc2b93a80b33c329f16f8a140302809eea0ebbdb ;; \
      *) echo "unsupported architecture: $TARGETARCH" >&2; exit 1 ;; \
    esac \
    && curl -fsSLo /tmp/rustup-init "https://static.rust-lang.org/rustup/archive/1.29.4/${rust}-unknown-linux-gnu/rustup-init" \
    && echo "${rust_sum}  /tmp/rustup-init" | sha256sum -c - \
    && chmod +x /tmp/rustup-init \
    && /tmp/rustup-init -y --no-modify-path --profile minimal --default-toolchain 1.100.1 --component rustfmt,clippy \
    && rm /tmp/rustup-init \
    && curl -fsSLo /tmp/go.tar.gz "https://go.dev/dl/go1.27.5.linux-${TARGETARCH:-amd64}.tar.gz" \
    && echo "${go_sum}  /tmp/go.tar.gz" | sha256sum -c - \
    && tar -C /usr/local -xzf /tmp/go.tar.gz \
    && rm /tmp/go.tar.gz \
    && chown -R node:node /opt/rustup /opt/cargo

ENV NEXT_TELEMETRY_DISABLED=1 npm_config_update_notifier=false npm_config_fund=false npm_config_audit=false \
    PATH=/opt/python/bin:/opt/cargo/bin:/usr/local/go/bin:$PATH MPLBACKEND=Agg PYTHONDONTWRITEBYTECODE=1
USER node
WORKDIR /opt/templates
RUN npx --yes create-next-app@16.5.3 nextjs --yes --ts --tailwind --eslint --app --no-src-dir \
      --import-alias "@/*" --use-npm --disable-git \
    && rm -f nextjs/next.config.* \
    && npm cache clean --force
COPY --chown=node:node deploy/sandbox/next.config.ts /opt/templates/nextjs/next.config.ts
RUN npm create --yes vite@9.4.2 vite -- --template react-ts --no-interactive \
    && cd vite && rm -rf src/App.css src/assets && npm pkg set name=app \
    && npm install && npm install -D tailwindcss@4.3.5 @tailwindcss/vite@4.3.5 \
    && npm cache clean --force
COPY --chown=node:node deploy/sandbox/vite/ /opt/templates/vite/
WORKDIR /workspace
CMD ["sleep", "infinity"]
