/** Makes a video from scratch: films the made-up hanabotti, and writes the MP4 and its subtitles. */
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { compose, RATE } from "./compose.ts";
import { long } from "./long.ts";
import { LONG, SHORT } from "./scenes.ts";
import { short } from "./short.ts";
import { shoot } from "./studio.ts";
import { lay, subtitles } from "./timeline.ts";

const VIDEOS = new Map([
  ["60s", { script: short, scenes: SHORT, file: "hanabotti" }],
  ["3min", { script: long, scenes: LONG, file: "hanabotti-3min" }],
]);

const [which = "", target = join(homedir(), "Movies/hanabotti")] = process.argv.slice(2);
const video = VIDEOS.get(which);
if (!video) {
  console.error(`どちらを作るかを書く: ${[...VIDEOS.keys()].join("、")}`);
  process.exit(1);
}
const { script, scenes, file } = video;
const folder = mkdtempSync(join(tmpdir(), "hanabotti-video-"));
try {
  // Before the filming, which takes a minute.
  const text = subtitles(scenes);
  mkdirSync(join(folder, "video"));
  const icon = join(folder, "icon.png");
  execFileSync("sips", ["-s", "format", "png", fileURLToPath(new URL("../app/AppIcon.icns", import.meta.url)), "--out", icon], { stdio: "ignore" });
  console.log("撮っている");
  const film = await shoot(folder, script);
  const pieces = lay(scenes, film.parts);
  console.log("つないでいる");
  await compose(folder, icon, scenes, pieces, film);
  const made = join(folder, `${file}.mp4`);
  execFileSync("ffmpeg", [
    ...["-v", "error", "-framerate", String(RATE), "-i", join(folder, "video/%05d.png")],
    ...["-c:v", "libx264", "-preset", "slow", "-crf", "16", "-vf", "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p"],
    ...["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709", "-movflags", "+faststart", made],
  ]);
  mkdirSync(target, { recursive: true });
  // The folder may be on another disk, where a rename does not reach.
  execFileSync("cp", [made, join(target, `${file}.new.mp4`)]);
  renameSync(join(target, `${file}.new.mp4`), join(target, `${file}.mp4`));
  writeFileSync(join(target, `${file}.srt`), text);
  console.log(join(target, `${file}.mp4`));
} finally {
  rmSync(folder, { recursive: true, force: true });
}
