"""The Referer probe: a page on 127.0.0.1 that follows links and submits
forms, each in a frame of its own, with each of ATTRIBUTES, and tells in
window.__done which Referer the server had of each ("page" for the
frame's whole address, "origin", or "none").
python -I referrer_server.py <port>"""
import http.server, json, sys

FOLLOWED = {
    'a': "<a id=x {} href='/to?{}'>a</a>",
    'area': "<map name=m><area id=x {} href='/to?{}'></map><img usemap=#m>",
    'svg a': "<svg><a id=x {} href='/to?{}'><text>a</text></a></svg>",
    'form, its button, GET': "<form {} action=/to><input type=hidden name={}><button id=x>b</button></form>",
    'form, its button, POST': "<form {} action='/to?{}' method=post><button id=x>b</button></form>",
    'form.submit(), GET': "<form id=f {} action=/to><input type=hidden name={}></form>",
    'form.submit(), POST': "<form id=f {} action='/to?{}' method=post></form>",
}
ATTRIBUTES = ['', 'rel=noreferrer', 'referrerpolicy=origin']
CASES = [(f, a) for f in FOLLOWED for a in ATTRIBUTES]
PAGE = '''<!doctype html><script>const heard = {};
onmessage = (e) => { heard[e.data[0]] = e.data[1];
  if (Object.keys(heard).length == %d) __done = %s.map(([what, attribute], i) => what + ', ' + (attribute || 'plain') + ': ' + heard[i]); };
</script>%s''' % (len(CASES), json.dumps(CASES), ''.join(f"<iframe src='/from?{i}'></iframe>" for i in range(len(CASES))))

class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        path, _, query = self.path.partition('?')
        body = PAGE if path == '/' else ''
        if path == '/from':
            what, attribute = CASES[int(query)]
            go = 'f.submit()' if 'submit()' in what else "x.dispatchEvent(new MouseEvent('click', {bubbles: true, cancelable: true}))"
            body = FOLLOWED[what].format(attribute, query) + f'<script>{go}</script>'
        elif path == '/to':
            referer = self.headers.get('Referer')
            said = 'none' if referer is None else 'page' if '/from' in referer else 'origin'
            body = f"<script>parent.postMessage([{int(query.rstrip('='))}, '{said}'], '*')</script>"
        self.send_response(200)
        self.send_header('Content-Type', 'text/html; charset=utf-8')
        self.end_headers()
        self.wfile.write(body.encode())
    def do_POST(self):
        self.rfile.read(int(self.headers.get('Content-Length', 0)))
        self.do_GET()
    def log_message(self, *a):
        pass

http.server.ThreadingHTTPServer(('127.0.0.1', int(sys.argv[1])), Handler).serve_forever()
