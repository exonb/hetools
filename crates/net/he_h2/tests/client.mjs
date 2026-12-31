// Everything over one connection; ends with an error if an answer is not as it should be.
import { connect, constants } from "node:http2";
import { deepEqual as is, ok } from "node:assert/strict";

// (Node breaks off streams itself when more than 10 MB wait in its session)
const s = connect(`http://127.0.0.1:${process.argv[2]}`, { maxSessionMemory: 200, settings: { initialWindowSize: 100_000 } });
s.on("error", e => { console.error(e); process.exit(1); });
const remote = await new Promise(r => s.once("remoteSettings", r));
ok(remote.enableConnectProtocol && remote.maxConcurrentStreams === 100);

const ask = (head, body) => new Promise((done, fail) => {
  const r = s.request(head, { endStream: body === undefined && head[":method"] !== "POST" });
  const parts = [];
  let answer;
  r.on("response", h => (answer = h)).on("data", d => parts.push(d)).on("error", fail);
  r.on("close", () => done({ head: answer, body: Buffer.concat(parts), code: r.rstCode }));
  if (body !== undefined) r.end(body);
});
const pattern = n => Buffer.from(Array.from({ length: n }, (_, i) => i % 251));

const small = await ask({ ":path": "/nothing" });
is([small.head[":status"], String(small.body), small.head["content-type"]], [404, "not here", "text/plain; charset=utf-8"]);
const head = await ask({ ":method": "HEAD", ":path": "/big?n=1000" });
is([head.head["content-length"], head.body.length], ["1000", 0]);
const cookies = await ask({ ":path": "/cookies?q=%C3%A9+1", cookie: ["a=b", "c=d"] });
is(String(cookies.body), "a=b; c=d|\u00e9 1");
is(String((await ask({ ":path": "/events" })).body), [0, 1, 2, 3, 4].map(i => `data: ${i}\n\n`).join(""));

// many at once, larger than every window, both ways
const sizes = Array.from({ length: 60 }, (_, i) => [0, 1, 16384, 70_000, 1_500_000][i % 5]);
const all = await Promise.all(sizes.map((n, i) => ask({ ":path": `/big?n=${n}`, priority: ["u=1", "u=5, i", "i"][i % 3] })));
all.forEach((a, i) => ok(a.code === 0 && a.body.equals(pattern(sizes[i])), `big ${i}`));
const up = pattern(6_000_000);
const back = await Promise.all([1, 2, 3].map(() => ask({ ":method": "POST", ":path": "/echo" }, up)));
back.forEach(a => ok(a.code === 0 && a.head["x-method"] === "post" && a.body.equals(up)));
is(String((await ask({ ":method": "POST", ":path": "/sum" }, up)).body), `${up.length} ${up.reduce((a, b) => a + b, 0)}`);
// one that is not read by the server, and one that the client gives up
is((await ask({ ":method": "POST", ":path": "/nothing" }, pattern(200_000))).head[":status"], 404);
await new Promise(done => {
  const r = s.request({ ":path": "/endless" });
  r.once("data", () => r.close(constants.NGHTTP2_CANCEL)).on("close", done);
});
// a tunnel
await new Promise((done, fail) => {
  const t = s.request({ ":method": "CONNECT", ":protocol": "websocket", ":path": "/ws", ":scheme": "http", ":authority": "x" });
  let got = "";
  t.on("response", h => (is(h[":status"], 200), t.write("one ")));
  t.on("data", d => ((got += d), got === "one " ? t.write("two ") : got === "one two " && t.end("three")));
  t.on("end", () => (got === "one two three" ? done() : fail(new Error(got)))).on("error", fail);
});
await new Promise(r => s.ping((e, _, b) => (ok(!e && b.length === 8), r())));
s.close(() => console.log("fine"));
