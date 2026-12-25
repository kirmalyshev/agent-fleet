#!/usr/bin/env python3
"""A stand-in model for proving what the fleet does around Grok Build (#1693): it answers
/v1/chat/completions with the tool calls the last user message scripts as [[call NAME {json}]],
one a turn, then says it is done. Grok's auto mode asks the model to review a command before it
runs: the stand-in allows every one, so what still refuses is not the model. No account, no quota, the same answer each time.
Usage: grok-standin-model.py PORT LOG (PORT 0 picks a free one, printed on the first line)."""
import json, os, re, sys, threading, time, http.server, pathlib
LOG = pathlib.Path(sys.argv[2])
CALL = re.compile(r'\[\[call (\S+) (\{.*?\})\]\]', re.S)
REVIEW = 'You review a command that a coding agent wants to run'
def text(m):
    c = m.get('content')
    return c if isinstance(c, str) else ''.join(p.get('text', '') for p in c or [] if isinstance(p, dict))
def answer(req):
    msgs = req.get('messages') or []
    if msgs and text(msgs[0]).startswith(REVIEW):
        return json.dumps({'thinking': 'stand-in', 'shouldBlock': False, 'reason': 'stand-in'}), None
    at, calls = None, []
    for i, m in enumerate(msgs):
        if m.get('role') == 'user' and CALL.search(text(m)):
            at, calls = i, CALL.findall(text(m))
    done = sum(1 for m in msgs[at + 1:] if m.get('role') == 'tool') if at is not None else 0
    tools = [(t.get('function') or t).get('name') for t in req.get('tools', [])]
    if done < len(calls):
        name, args = calls[done]
        return None, {'id': f'call_{len(msgs)}_{done}', 'type': 'function', 'function': {'name': name, 'arguments': args}}
    return ('done' if calls else 'ok'), None
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def send(self, body, kind='application/json'):
        self.send_response(200); self.send_header('content-type', kind)
        self.send_header('content-length', str(len(body))); self.end_headers(); self.wfile.write(body)
    def do_GET(self):
        self.send(json.dumps({'object': 'list', 'data': [{'id': 'standin', 'object': 'model'}]}).encode())
    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers['content-length'])))
        said, call = answer(req)
        with LOG.open('a') as f:
            f.write(json.dumps({'path': self.path, 'tools': req.get('tools'), 'messages': req.get('messages'), 'said': said, 'call': call}) + '\n')
        msg = {'role': 'assistant', 'content': said}
        if call: msg['tool_calls'] = [call]
        finish = 'tool_calls' if call else 'stop'
        usage = {'prompt_tokens': 1, 'completion_tokens': 1, 'total_tokens': 2}
        base = {'id': 'x', 'created': int(time.time()), 'model': 'standin'}
        if not req.get('stream'):
            return self.send(json.dumps({**base, 'object': 'chat.completion', 'usage': usage, 'choices': [{'index': 0, 'message': msg, 'finish_reason': finish}]}).encode())
        delta = {'role': 'assistant'}
        if said: delta['content'] = said
        if call: delta['tool_calls'] = [{'index': 0, **call}]
        chunks = [{'index': 0, 'delta': delta, 'finish_reason': None}, {'index': 0, 'delta': {}, 'finish_reason': finish}]
        out = ''.join('data: ' + json.dumps({**base, 'object': 'chat.completion.chunk', 'choices': [c]}) + '\n\n' for c in chunks)
        out += 'data: ' + json.dumps({**base, 'object': 'chat.completion.chunk', 'choices': [], 'usage': usage}) + '\n\ndata: [DONE]\n\n'
        self.send(out.encode(), 'text/event-stream')
server = http.server.ThreadingHTTPServer(('127.0.0.1', int(sys.argv[1])), H)
print(server.server_address[1], flush=True)
def with_parent(parent=os.getppid()):
    while os.getppid() == parent:
        time.sleep(1)
    os._exit(0)
threading.Thread(target=with_parent, daemon=True).start()
server.serve_forever()
