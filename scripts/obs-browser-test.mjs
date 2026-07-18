import { createHash, randomUUID } from 'node:crypto';
import { readFile, mkdir, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import path from 'node:path';
import process from 'node:process';

const port = Number(process.env.OBS_WS_PORT ?? 4457);
const password = process.env.OBS_WS_PASSWORD ?? 'obsntsc-test';
const outputDir = path.resolve(process.argv[2] ?? 'target/obs-browser-test');
const fixture = path.resolve('tests/fixtures/browser-source.html');
const inputName = 'NTSC Browser Fixture';
const filterName = 'NTSC / VHS Effect';
const mode = process.env.OBS_TEST_MODE ?? 'acceptance';
const width = Number(process.env.OBS_TEST_WIDTH ?? 640);
const height = Number(process.env.OBS_TEST_HEIGHT ?? 480);
const fps = Number(process.env.OBS_TEST_FPS ?? 30);
const benchmarkFrames = Number(process.env.OBS_TEST_FRAMES ?? 300);

const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const sha256 = value => createHash('sha256').update(value).digest('base64');

class ObsWebSocket {
  constructor(socket) {
    this.socket = socket;
    this.messages = [];
    this.waiters = [];
    socket.addEventListener('message', event => {
      const message = JSON.parse(event.data);
      const waiter = this.waiters.find(entry => entry.predicate(message));
      if (waiter) {
        this.waiters.splice(this.waiters.indexOf(waiter), 1);
        waiter.resolve(message);
      } else {
        this.messages.push(message);
      }
    });
  }

  waitFor(predicate) {
    const index = this.messages.findIndex(predicate);
    if (index !== -1) return Promise.resolve(this.messages.splice(index, 1)[0]);
    return new Promise(resolve => this.waiters.push({ predicate, resolve }));
  }

  send(op, data) {
    this.socket.send(JSON.stringify({ op, d: data }));
  }

  async request(requestType, requestData = {}) {
    const requestId = randomUUID();
    this.send(6, { requestType, requestId, requestData });
    const response = await this.waitFor(
      message => message.op === 7 && message.d.requestId === requestId,
    );
    if (!response.d.requestStatus.result) {
      const status = response.d.requestStatus;
      throw new Error(`${requestType} failed (${status.code}): ${status.comment ?? 'unknown error'}`);
    }
    return response.d.responseData ?? {};
  }
}

async function connect() {
  let lastError;
  for (let attempt = 0; attempt < 60; attempt++) {
    try {
      const socket = new WebSocket(`ws://127.0.0.1:${port}`, 'obswebsocket.json');
      await new Promise((resolve, reject) => {
        socket.addEventListener('open', resolve, { once: true });
        socket.addEventListener('error', reject, { once: true });
      });
      const obs = new ObsWebSocket(socket);
      const hello = await obs.waitFor(message => message.op === 0);
      const identify = { rpcVersion: hello.d.rpcVersion };
      if (hello.d.authentication) {
        const secret = sha256(password + hello.d.authentication.salt);
        identify.authentication = sha256(secret + hello.d.authentication.challenge);
      }
      obs.send(1, identify);
      await obs.waitFor(message => message.op === 2);
      return obs;
    } catch (error) {
      lastError = error;
      await sleep(250);
    }
  }
  throw new Error(`Could not connect to OBS on port ${port}: ${lastError}`);
}

async function waitForVersion(obs) {
  let lastError;
  for (let attempt = 0; attempt < 60; attempt++) {
    try {
      return await obs.request('GetVersion');
    } catch (error) {
      if (!error.message.includes('(207)')) throw error;
      lastError = error;
      await sleep(250);
    }
  }
  throw new Error(`OBS websocket connected but the frontend never became ready: ${lastError}`);
}

async function screenshot(obs, name, imageWidth = width, imageHeight = height) {
  const response = await obs.request('GetSourceScreenshot', {
    sourceName: inputName,
    imageFormat: 'png',
    imageWidth,
    imageHeight,
    imageCompressionQuality: 100,
  });
  const encoded = response.imageData.replace(/^data:image\/png;base64,/, '');
  const png = Buffer.from(encoded, 'base64');
  await writeFile(path.join(outputDir, `${name}.png`), png);
  return png;
}

const filterFrom = response => response.filters.find(filter => filter.filterName === filterName);

async function setFilter(obs, filterSettings) {
  await obs.request('SetSourceFilterSettings', {
    sourceName: inputName,
    filterName,
    filterSettings,
    overlay: true,
  });
  await sleep(500);
  return filterFrom(await obs.request('GetSourceFilterList', { sourceName: inputName }));
}

async function main() {
  await mkdir(outputDir, { recursive: true });
  const fixtureHtml = await readFile(fixture);
  const server = createServer((_request, response) => {
    response.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
    response.end(fixtureHtml);
  });
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  const fixtureUrl = `http://127.0.0.1:${server.address().port}/`;
  let obs;

  try {
    obs = await connect();
    const version = await waitForVersion(obs);
    const scenes = await obs.request('GetSceneList');
    const sceneName = scenes.currentProgramSceneName;
    const inputs = await obs.request('GetInputList');
    if (inputs.inputs.some(input => input.inputName === inputName)) {
      await obs.request('RemoveInput', { inputName });
      await sleep(500);
    }

    await obs.request('CreateInput', {
      sceneName,
      inputName,
      inputKind: 'browser_source',
      inputSettings: {
        is_local_file: false,
        url: fixtureUrl,
        width,
        height,
        fps,
        reroute_audio: false,
      },
      sceneItemEnabled: true,
    });
    await sleep(2000);
    const active = await obs.request('GetSourceActive', { sourceName: inputName });
    const inputSettings = await obs.request('GetInputSettings', { inputName });
    await writeFile(
      path.join(outputDir, 'source.json'),
      `${JSON.stringify({ active, inputSettings }, null, 2)}\n`,
    );

    if (mode === 'acceptance') await screenshot(obs, 'unfiltered');
    if (mode === 'source-only') {
      await screenshot(obs, 'source-only');
      await sleep(2000);
      const stats = await obs.request('GetStats');
      await writeFile(path.join(outputDir, 'stats.json'), `${JSON.stringify(stats, null, 2)}\n`);
      await writeFile(
        path.join(outputDir, 'version.json'),
        `${JSON.stringify({ obsVersion: version.obsVersion, obsWebSocketVersion: version.obsWebSocketVersion }, null, 2)}\n`,
      );
      await obs.request('RemoveInput', { inputName });
      await sleep(1500);
      console.log(`Browser Source ${mode} artifacts written to ${outputDir}`);
      return;
    }
    await obs.request('CreateSourceFilter', {
      sourceName: inputName,
      filterName,
      filterKind: 'obs_ntsc_filter',
      filterSettings: { preset: 0, intensity: 1 },
    });
    await sleep(1000);
    const initialFilter = filterFrom(
      await obs.request('GetSourceFilterList', { sourceName: inputName }),
    );
    if (!initialFilter) throw new Error('OBS discarded the NTSC filter after creation');

    if (mode === 'benchmark') {
      await sleep(2000);
      const before = await obs.request('GetStats');
      await sleep(Math.ceil(benchmarkFrames * 1000 / fps) + 750);
      const after = await obs.request('GetStats');
      await screenshot(obs, 'benchmark');
      const benchmark = {
        width,
        height,
        fps,
        requestedFrames: benchmarkFrames,
        observedFrames: after.renderTotalFrames - before.renderTotalFrames,
        renderSkippedFrames: after.renderSkippedFrames - before.renderSkippedFrames,
        averageFrameRenderTimeMs: after.averageFrameRenderTime,
        activeFps: after.activeFps,
        before,
        after,
      };
      if (width === 1280 && height === 720 && benchmark.renderSkippedFrames !== 0) {
        throw new Error(`720p30 benchmark skipped ${benchmark.renderSkippedFrames} render frames`);
      }
      await writeFile(
        path.join(outputDir, 'benchmark.json'),
        `${JSON.stringify(benchmark, null, 2)}\n`,
      );
    } else if (mode === 'acceptance') {
      const filtered = await screenshot(obs, 'filtered');
      await sleep(500);
      const filteredNext = await screenshot(obs, 'filtered-next');
      if (filtered.equals(filteredNext)) throw new Error('filtered Browser Source did not animate');

      const zeroSettings = await setFilter(obs, { intensity: 0 });
      await screenshot(obs, 'passthrough');
      if (zeroSettings?.filterSettings.intensity !== 0) {
        throw new Error('OBS did not retain zero intensity');
      }

      const presetSettings = {};
      for (const [name, preset] of [['vhs', 0], ['broadcast', 1], ['composite', 2]]) {
        const filter = await setFilter(obs, { preset, intensity: 1 });
        presetSettings[name] = filter.filterSettings;
        await screenshot(obs, `preset-${name}`);
      }

      const customPath = path.join(outputDir, 'custom-preset.json');
      const customPreset = { ...presetSettings.composite, luma_smear: 0 };
      for (const key of ['preset', 'intensity', '_last_applied_preset', '_last_applied_json']) {
        delete customPreset[key];
      }
      await writeFile(customPath, `${JSON.stringify(customPreset, null, 2)}\n`);
      const customFilter = await setFilter(obs, {
        preset: 3,
        custom_json: customPath,
        intensity: 1,
      });
      presetSettings.custom = customFilter.filterSettings;
      await screenshot(obs, 'preset-custom');
      if (customFilter.filterSettings.luma_smear !== 0) {
        throw new Error('custom JSON preset was not applied');
      }

      await setFilter(obs, { luma_smear: 0.123 });
      const persisted = await setFilter(obs, { intensity: 0.75 });
      if (persisted.filterSettings.luma_smear !== 0.123) {
        throw new Error('slider edit was overwritten while the selected preset was unchanged');
      }
      await writeFile(
        path.join(outputDir, 'preset-settings.json'),
        `${JSON.stringify(presetSettings, null, 2)}\n`,
      );

      const resizedWidth = 800;
      const resizedHeight = 450;
      await obs.request('SetInputSettings', {
        inputName,
        inputSettings: { width: resizedWidth, height: resizedHeight },
        overlay: true,
      });
      await sleep(1000);
      const resized = await screenshot(obs, 'resized', resizedWidth, resizedHeight);
      if (resized.readUInt32BE(16) !== resizedWidth || resized.readUInt32BE(20) !== resizedHeight) {
        throw new Error('resized screenshot has stale dimensions');
      }

      await obs.request('RemoveSourceFilter', { sourceName: inputName, filterName });
      await sleep(250);
      await obs.request('CreateSourceFilter', {
        sourceName: inputName,
        filterName,
        filterKind: 'obs_ntsc_filter',
        filterSettings: { preset: 0, intensity: 1 },
      });
      await sleep(750);
      await screenshot(obs, 'readded', resizedWidth, resizedHeight);

      const temporaryScene = `NTSC acceptance ${randomUUID()}`;
      await obs.request('CreateScene', { sceneName: temporaryScene });
      await obs.request('SetCurrentProgramScene', { sceneName: temporaryScene });
      await sleep(250);
      await obs.request('SetCurrentProgramScene', { sceneName });
      await sleep(750);
      await screenshot(obs, 'after-scene-switch', resizedWidth, resizedHeight);
      await obs.request('RemoveScene', { sceneName: temporaryScene });

      const stats = await obs.request('GetStats');
      await writeFile(path.join(outputDir, 'stats.json'), `${JSON.stringify(stats, null, 2)}\n`);
      await writeFile(
        path.join(outputDir, 'zero-settings.json'),
        `${JSON.stringify(zeroSettings, null, 2)}\n`,
      );
    } else {
      throw new Error(`unknown OBS_TEST_MODE ${mode}`);
    }

    await writeFile(
      path.join(outputDir, 'version.json'),
      `${JSON.stringify({ obsVersion: version.obsVersion, obsWebSocketVersion: version.obsWebSocketVersion }, null, 2)}\n`,
    );
    await obs.request('RemoveInput', { inputName });
    await sleep(1500);
    console.log(`Browser Source ${mode} artifacts written to ${outputDir}`);
  } finally {
    obs?.socket.close();
    await new Promise(resolve => server.close(resolve));
  }
}

main().catch(error => {
  console.error(error.stack ?? error);
  process.exitCode = 1;
});
