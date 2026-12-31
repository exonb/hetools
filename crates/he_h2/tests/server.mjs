// Says its port, answers until its input ends.
import { createServer } from "node:http2";

const s = createServer({ settings: { initialWindowSize: 1_000_000, maxConcurrentStreams: 30 }, maxSessionMemory: 200 });
s.on("stream", (r, h) => {
  r.on("error", () => {});
  switch (h[":path"]) {
    case "/echo":
      r.additionalHeaders({ ":status": 103, link: "</x>" });
      r.respond({ ":status": 200, "x-method": h[":method"], "set-cookie": ["a=b", "c=d"] });
      return r.pipe(r);
    case "/sum": {
      let n = 0;
      r.on("data", d => (n += d.length));
      return r.on("end", () => (r.respond({ ":status": 200, "content-type": "text/plain" }, { waitForTrailers: true }), r.on("wantTrailers", () => r.sendTrailers({ "x-end": "1" })), r.end(String(n))));
    }
    case "/reset":
      return r.close(7);
    case "/leave":
      r.respond({ ":status": 200 });
      r.end("bye");
      return r.session.close();
    default:
      r.respond({ ":status": 404 });
      r.end(`${h[":authority"]} ${h["x-a"]}`);
  }
});
s.listen(0, "127.0.0.1", () => console.log(s.address().port));
process.stdin.on("end", () => process.exit()).resume();
