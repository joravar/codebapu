// Renders a video from scenes.html and the narration made by tts.py.
//
//   node render.js reel                 -> out/codebapu-reel.mp4
//   node render.js youtube              -> out/codebapu-youtube.mp4
//   node render.js reel --preview 3,9   -> out/reel/preview-3.png, preview-9.png (frames at those seconds)
const { spawn } = require('child_process');
const fs = require('fs');
const path = require('path');
const puppeteer = require('puppeteer-core');

const FPS = 30;
const EDGE = [
  'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
  'C:/Program Files/Microsoft/Edge/Application/msedge.exe',
  'C:/Program Files/Google/Chrome/Application/chrome.exe',
].find((p) => fs.existsSync(p));

async function main() {
  const name = process.argv[2] || 'reel';
  const previewAt = process.argv.includes('--preview') ? process.argv[process.argv.indexOf('--preview') + 1] : null;
  const dir = path.join(__dirname, 'out', name);
  const timeline = JSON.parse(fs.readFileSync(path.join(dir, 'timeline.json'), 'utf8'));
  const { width, height, duration } = timeline;

  const browser = await puppeteer.launch({
    executablePath: EDGE,
    headless: true,
    args: ['--allow-file-access-from-files', '--disable-gpu', '--hide-scrollbars', '--force-color-profile=srgb'],
  });
  try {
    const page = await browser.newPage();
    await page.setViewport({ width, height, deviceScaleFactor: 1 });
    await page.goto('file:///' + path.join(__dirname, 'scenes.html').replace(/\\/g, '/'));
    await page.evaluate((tl) => window.load(tl), timeline);

    if (previewAt) {
      for (const s of previewAt.split(',').map(Number)) {
        await page.evaluate((t) => window.renderAt(t), s);
        const file = path.join(dir, `preview-${s}.png`);
        await page.screenshot({ path: file, clip: { x: 0, y: 0, width, height } });
        console.log(file);
      }
      return;
    }

    const out = path.join(__dirname, 'out', `codebapu-${name}.mp4`);
    const ffmpeg = spawn('ffmpeg', [
      '-y', '-v', 'error',
      '-f', 'image2pipe', '-framerate', String(FPS), '-c:v', 'mjpeg', '-i', '-',
      '-i', path.join(dir, 'narration.wav'),
      '-c:v', 'libx264', '-preset', 'medium', '-crf', '18', '-pix_fmt', 'yuv420p', '-r', String(FPS),
      '-c:a', 'aac', '-b:a', '192k', '-shortest', '-movflags', '+faststart', out,
    ], { stdio: ['pipe', 'inherit', 'inherit'] });
    const done = new Promise((res, rej) => ffmpeg.on('close', (c) => (c === 0 ? res() : rej(new Error(`ffmpeg exited ${c}`)))));

    const frames = Math.ceil(duration * FPS);
    const started = Date.now();
    for (let f = 0; f < frames; f++) {
      await page.evaluate((t) => window.renderAt(t), f / FPS);
      const jpg = await page.screenshot({ type: 'jpeg', quality: 92, clip: { x: 0, y: 0, width, height } });
      if (!ffmpeg.stdin.write(jpg)) await new Promise((r) => ffmpeg.stdin.once('drain', r));
      if (f % (FPS * 5) === 0) {
        const pct = ((f / frames) * 100).toFixed(0);
        process.stdout.write(`  ${name}: ${pct}% (${(f / FPS).toFixed(0)}s of ${duration.toFixed(0)}s, ${((Date.now() - started) / 1000).toFixed(0)}s elapsed)\n`);
      }
    }
    ffmpeg.stdin.end();
    await done;
    console.log(`  wrote ${out}`);
  } finally {
    await browser.close();
  }
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
