// Runs in the browser; what it finds goes to /result. `H3` is the origin of the HTTP/3 server, `HASH` the hash of its certificate.
const said = [];
const check = (what, good, more) => said.push(`${good ? "ok" : "BAD"} ${what}${good ? "" : " " + more}`);
const text = (s) => new TextDecoder().decode(s);
const bytes = (n) => Uint8Array.from({ length: n }, (_, i) => (i * 7) % 251);
const same = (a, b) => a.length === b.length && a.every((x, i) => x === b[i]);

async function all(readable) {
  return new Uint8Array(await new Response(readable).arrayBuffer());
}

async function send(writable, data) {
  const w = writable.getWriter();
  await w.write(data);
  await w.close();
}

async function http() {
  check("hello", (await (await fetch("/say?q=a%20b")).text()) === "GET a b", "");
  const seen = performance.getEntriesByType("resource").find((e) => e.name.includes("/say"));
  check("over h3", seen.nextHopProtocol === "h3", seen.nextHopProtocol);
  const data = bytes(3_000_000);
  check("echo", same(new Uint8Array(await (await fetch("/echo", { method: "POST", body: data })).arrayBuffer()), data));
  const many = await Promise.all([...Array(60).keys()].map(async (i) => (await fetch(`/say?q=${i}`)).text()));
  check("many", many.every((t, i) => t === `GET ${i}`), many);
  const head = await fetch("/say?q=1", { method: "HEAD", headers: { "x-long": "z".repeat(5000) } });
  check("head", head.status === 200 && head.headers.get("content-length") === "6", head.status);
  check("missing", (await fetch("/nowhere")).status === 404);
  const stop = new AbortController();
  const endless = await fetch("/endless", { signal: stop.signal });
  await endless.body.getReader().read();
  stop.abort();
  const events = new EventSource("/events");
  let got = "";
  await new Promise((r) => (events.onmessage = (e) => (got += e.data) === "01234" && r()));
  events.close();
  check("events", true);
  const broken = await fetch("/half").then((r) => r.text()).then(() => false, () => true);
  check("half an answer is an error", broken);
}

async function transport() {
  const options = { serverCertificateHashes: [{ algorithm: "sha-256", value: Uint8Array.from(HASH.match(/../g), (x) => parseInt(x, 16)) }] };
  const no = new WebTransport(`${H3}/refused`, options);
  no.closed.catch(() => {});
  check("refused", await no.ready.then(() => false, () => true));
  const t = new WebTransport(`${H3}/room`, options);
  await t.ready;
  const data = bytes(1_000_000);
  const both = await t.createBidirectionalStream();
  const [echo] = await Promise.all([all(both.readable), send(both.writable, data)]);
  check("stream both ways", same(echo, data), echo.length);
  // what is sent one way comes back one way
  const ways = t.incomingUnidirectionalStreams.getReader();
  await send(await t.createUnidirectionalStream(), data);
  check("stream one way", same(await all((await ways.read()).value), data));
  const opened = (await t.incomingBidirectionalStreams.getReader().read()).value;
  await send(opened.writable, new TextEncoder().encode("fine"));
  check("stream of the server", text(await all(opened.readable)) === "how is it? fine");
  const grams = t.datagrams.readable.getReader();
  const w = t.datagrams.writable.getWriter();
  const timer = setInterval(() => w.write(new Uint8Array([1, 2, 3])), 20);
  const d = (await grams.read()).value;
  clearInterval(timer);
  check("datagram", same(d, [1, 2, 3]), d);
  // codes of streams that are broken off, in both directions
  const cut = await t.createBidirectionalStream();
  const cw = cut.writable.getWriter();
  await cw.write(new TextEncoder().encode("break"));
  const e = await cut.readable.getReader().read().then(() => null, (e) => e);
  check("reset", e?.streamErrorCode === 42, `${e} ${e?.streamErrorCode}`);
  const e2 = await cw.closed.then(() => null, (e) => e);
  check("stop", e2?.streamErrorCode === 43, `${e2} ${e2?.streamErrorCode}`);
  t.close({ closeCode: 77, reason: "bye" });
  await t.closed;
  const last = new WebTransport(`${H3}/short`, options);
  await last.ready;
  const end = await last.closed;
  check("closed by the server", end.closeCode === 99 && end.reason === "off you go", JSON.stringify(end));
}

(async () => {
  for (const part of PARTS) {
    await part().catch((e) => check(part.name, false, `${e} ${e.stack}`));
  }
  await fetch("/result", { method: "POST", body: said.join("\n") + `\n${navigator.userAgent}` });
})();
