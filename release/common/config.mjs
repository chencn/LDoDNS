// 发布构建输入：更新通道与公钥。
import { appendFileSync, writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
import { publicKey, signingKey } from "./update-signing.mjs";
import { workspaceVersion } from "./version.mjs";

export const version = () => workspaceVersion();
export const channelOf = (version) => version.includes("-") ? "beta" : "stable";
export const channelBase = () => "https://github.com/chencn/ldodns/releases/latest/download";

function releaseConfig({ version, key }) {
  return {
    version, channel: "stable", productName: "LDoDNS", identifier: "io.linuxdo.ldodns",
    updateChannels: `stable=${channelBase()}`, updatePublicKey: publicKey(key),
  };
}

function main() {
  const args = process.argv.slice(2);
  const value = (flag) => args.includes(flag) ? args[args.indexOf(flag) + 1] : undefined;
  const config = releaseConfig({ version: version(), key: signingKey() });
  if (value("--output")) writeFileSync(value("--output"), `${JSON.stringify(config)}\n`);
  else process.stdout.write(`${JSON.stringify(config)}\n`);
  if (process.env.GITHUB_ENV) {
    appendFileSync(process.env.GITHUB_ENV,
      `LDODNS_UPDATE_CHANNELS=${config.updateChannels}\nLDODNS_UPDATE_PUBLIC_KEY=${config.updatePublicKey}\n`);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try { main(); } catch (error) { console.error(error.message); process.exitCode = 1; }
}
