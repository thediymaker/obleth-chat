import html, http.server as h, io, os, sys, urllib.parse as u

class H(h.SimpleHTTPRequestHandler):
    def end_headers(self):
        self.send_header("Cache-Control", "no-store")
        super().end_headers()

    def send_head(self):
        parts = u.unquote(self.path.split("?")[0].split("#")[0]).split("/")
        if any(p.startswith(".") and p != ".well-known" for p in parts):
            return self.send_error(404)
        return super().send_head()

    def list_directory(self, path):
        names = sorted(n for n in os.listdir(path) if n.lower().endswith((".html", ".htm")) and n[0] != ".")
        if not names:
            return self.send_error(404)
        links = "".join("<li><a href=\"%s\">%s</a>" % (u.quote("./" + n), html.escape(n)) for n in names)
        page = ("<!doctype html><meta charset=utf-8><title>Pages</title><ul>%s</ul>" % links).encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(page)))
        self.end_headers()
        return io.BytesIO(page)

h.ThreadingHTTPServer(("0.0.0.0", int(sys.argv[1])), H).serve_forever()
