// Publishes a release to a server, which then offers it to clients as an update:
//   RID_SERVER=https://… RID_ADMIN_TOKEN=… node scripts/publish.mjs <version> <installer address> <installer .sig file> [notes] [--portable <address> <zip file>]
// The installer is expected beside its .sig file and the archive's .sig file beside the archive; sizes and
// digests are taken from the files. The same can be done on the "版本" page of the admin interface.
import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";

const args = process.argv.slice(2);
const at = args.indexOf("--portable");
const [portableUrl, portableFile] = at < 0 ? [] : args.splice(at, 3).slice(1);
const [version, url, signatureFile, notes = ""] = args;
if (!signatureFile || (at >= 0 && !portableFile)) {
  console.error("usage: node scripts/publish.mjs <version> <installer address> <installer .sig file> [notes] [--portable <address> <zip file>]");
  process.exit(2);
}
const signature = (file) => readFileSync(file, "utf8").trim();
const measure = (file) => {
  const bytes = readFileSync(file);
  return { sha256: createHash("sha256").update(bytes).digest("hex"), size: bytes.length };
};
const installer = signatureFile.replace(/\.sig$/, "");
const release = {
  version,
  url,
  signature: signature(signatureFile),
  ...(installer !== signatureFile && existsSync(installer) ? measure(installer) : {}),
  notes,
  ...(portableFile ? { portable: { url: portableUrl, signature: signature(`${portableFile}.sig`), ...measure(portableFile) } } : {}),
};
const server = (process.env.RID_SERVER ?? "http://127.0.0.1:8080").replace(/\/+$/, "");
const response = await fetch(`${server}/v1/update`, {
  method: "PUT",
  headers: { "content-type": "application/json", authorization: `Bearer ${process.env.RID_ADMIN_TOKEN}` },
  body: JSON.stringify(release),
});
console.log(response.status, await response.text());
process.exit(response.ok ? 0 : 1);
