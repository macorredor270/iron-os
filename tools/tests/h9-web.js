// H9.6/H9.7: packages from the public npm registry and web frameworks, run
// inside IRON OS. `node h9-web.js <step>`; npm.tar must be next to this file.
const assert = require('node:assert');
const { spawn, execFileSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');

const ROOT = '/tmp/web';
const NPM = `${ROOT}/npm/node_modules/npm/bin/npm-cli.js`;
const env = {
    ...process.env,
    HOME: `${ROOT}/home`,
    PATH: `${path.dirname(process.execPath)}:${process.env.PATH}`,
    npm_config_audit: 'false',
    npm_config_fund: 'false',
    npm_config_update_notifier: 'false',
    ASTRO_TELEMETRY_DISABLED: '1',
    NEXT_TELEMETRY_DISABLED: '1',
};

let dir;
// Runs to completion with the output on the serial console.
const run = (file, args) =>
    new Promise((resolve, reject) => {
        console.log(`$ ${path.basename(file)} ${args.join(' ')}`);
        let out = '';
        const child = spawn(file, args, { cwd: dir, env });
        for (const stream of [child.stdout, child.stderr]) {
            stream.on('data', (data) => {
                out += data;
                process.stdout.write(data);
            });
        }
        child.on('error', reject);
        child.on('close', (code, signal) =>
            code === 0 ? resolve(out) : reject(new Error(`${args.join(' ')}: ${signal || code}`)));
    });
const npm = (...args) => run(process.execPath, [NPM, ...args]);
const bin = (name, ...args) => npm('exec', '--offline', '--', name, ...args);
const file = (name, text) => {
    fs.mkdirSync(path.dirname(path.join(dir, name)), { recursive: true });
    fs.writeFileSync(path.join(dir, name), text);
};

// Starts a server, waits until `url` answers with `marker` and stops it.
async function serves(script, args, url, marker) {
    console.log(`$ node ${script} ${args.join(' ')}  # GET ${url}`);
    const child = spawn(process.execPath, [path.join(dir, script), ...args], {
        cwd: dir, env, stdio: 'inherit', detached: true,
    });
    let last = 'no answer';
    try {
        for (let i = 0; i < 240 && child.exitCode === null; i++) {
            try {
                const reply = await fetch(url, { signal: AbortSignal.timeout(120000) });
                const text = await reply.text();
                if (text.includes(marker)) return;
                last = `${reply.status} ${text.slice(0, 300)}`;
            } catch (error) {
                last = String(error.cause || error);
            }
            await new Promise((resolve) => setTimeout(resolve, 500));
        }
        throw new Error(`${url}: ${last} (server exit ${child.exitCode})`);
    } finally {
        try { process.kill(-child.pid, 'SIGKILL'); } catch { child.kill('SIGKILL'); }
    }
}

const steps = {
    async install() {
        await npm('install', 'is-odd');
        assert(fs.existsSync(path.join(dir, 'package-lock.json')));
        fs.rmSync(path.join(dir, 'node_modules'), { recursive: true });
        await npm('ci', '--offline'); // lockfile and cache
        assert.strictEqual(require(path.join(dir, 'node_modules/is-odd'))(3), true);
        const out = await npm('exec', '--yes', '--', 'semver@7', '1.2.3'); // npx
        assert.match(out, /1\.2\.3/);
    },
    async typescript() {
        await npm('install', 'typescript');
        file('a.ts', 'const n: number = 6 * 7;\nconsole.log(`TS ${n}`);\n');
        await bin('tsc', '--strict', '--target', 'es2022', 'a.ts');
        assert.match(await run(process.execPath, ['a.js']), /TS 42/);
    },
    async vite() {
        await npm('install', 'vite');
        file('index.html', '<div id="app"></div><script type="module" src="/main.js"></script>');
        file('main.js', 'document.querySelector("#app").textContent = "VITE-MARK"');
        await bin('vite', 'build');
        const [asset] = fs.readdirSync(path.join(dir, 'dist/assets'));
        assert.match(fs.readFileSync(path.join(dir, 'dist/assets', asset), 'utf8'), /VITE-MARK/);
        const vite = 'node_modules/vite/bin/vite.js';
        await serves(vite, ['--port', '5180', '--host', '127.0.0.1'], 'http://127.0.0.1:5180/main.js', 'VITE-MARK');
        await serves(vite, ['preview', '--port', '4180', '--host', '127.0.0.1'], 'http://127.0.0.1:4180/', 'id="app"');
    },
    async express() {
        await npm('install', 'express');
        file('s.js', `const app = require('express')();
app.get('/u/:id', (q, r) => r.json({ id: q.params.id }));
app.listen(3180, '127.0.0.1');`);
        await serves('s.js', [], 'http://127.0.0.1:3180/u/7', '{"id":"7"}');
    },
    async astro() {
        await npm('install', 'astro');
        file('package.json', JSON.stringify({ ...JSON.parse(fs.readFileSync(path.join(dir, 'package.json'))), type: 'module' }));
        file('src/pages/index.astro', '---\nconst n = 6 * 7;\n---\n<h1>ASTRO {n}</h1>\n');
        await bin('astro', 'build');
        assert.match(fs.readFileSync(path.join(dir, 'dist/index.html'), 'utf8'), /ASTRO 42/);
        const astro = 'node_modules/astro/bin/astro.mjs';
        await serves(astro, ['preview', '--port', '4181', '--host', '127.0.0.1'], 'http://127.0.0.1:4181/', 'ASTRO 42');
        await serves(astro, ['dev', '--port', '4182', '--host', '127.0.0.1'], 'http://127.0.0.1:4182/', 'ASTRO');
    },
    async react() {
        await npm('install', 'react', 'react-dom', 'vite', '@vitejs/plugin-react');
        file('vite.config.mjs', "import react from '@vitejs/plugin-react';\nexport default { plugins: [react()] };\n");
        file('index.html', '<div id="app"></div><script type="module" src="/main.jsx"></script>');
        file('main.jsx', `import { createRoot } from 'react-dom/client';
createRoot(document.querySelector('#app')).render(<h1>REACT-MARK</h1>);`);
        await bin('vite', 'build');
        file('ssr.js', `const { createElement } = require('react');
console.log(require('react-dom/server').renderToString(createElement('b', null, 6 * 7)));`);
        assert.match(await run(process.execPath, ['ssr.js']), /<b>42<\/b>/);
        await serves('node_modules/vite/bin/vite.js', ['--port', '5181', '--host', '127.0.0.1'],
            'http://127.0.0.1:5181/main.jsx', 'REACT-MARK');
    },
    // H12: the published package answers without signing in.
    async claude() {
        env.DISABLE_AUTOUPDATER = '1';
        env.CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC = '1';
        await npm('install', '@anthropic-ai/claude-code');
        // npm 12 does not run install scripts unasked; this one puts the native
        // binary of the platform in place of the placeholder.
        await run(process.execPath, ['node_modules/@anthropic-ai/claude-code/install.cjs']);
        const claude = path.join(dir, 'node_modules/.bin/claude');
        assert.match(await run(claude, ['--version']), /Claude Code/);
        assert.match(await run(claude, ['--help']), /Usage: claude/);
    },
    async next() {
        await npm('install', 'next', 'react', 'react-dom');
        file('app/layout.js', 'export default function L({ children }) { return <html><body>{children}</body></html>; }');
        file('app/page.js', 'export const dynamic = "force-dynamic";\nexport default function P() { return <h1>NEXT {6 * 7}</h1>; }');
        file('app/api/hello/route.js', 'export function GET() { return Response.json({ hello: "next" }); }');
        const next = 'node_modules/next/dist/bin/next';
        await bin('next', 'build');
        await serves(next, ['start', '-p', '3181', '-H', '127.0.0.1'], 'http://127.0.0.1:3181/api/hello', '"next"');
        await serves(next, ['start', '-p', '3182', '-H', '127.0.0.1'], 'http://127.0.0.1:3182/', 'NEXT <!-- -->42');
        await serves(next, ['dev', '-p', '3183', '-H', '127.0.0.1'], 'http://127.0.0.1:3183/api/hello', '"next"');
    },
};

async function main() {
    const name = process.argv[2];
    assert(steps[name], `unknown step ${name}`);
    fs.mkdirSync(`${ROOT}/home`, { recursive: true });
    if (!fs.existsSync(NPM)) {
        fs.mkdirSync(`${ROOT}/npm`, { recursive: true });
        execFileSync('tar', ['xf', path.join(__dirname, 'npm.tar')], { cwd: `${ROOT}/npm` });
    }
    dir = `${ROOT}/${name}`;
    fs.mkdirSync(dir, { recursive: true });
    file('package.json', '{"name":"demo","version":"1.0.0","private":true}');
    await steps[name]();
    // The files stay in RAM: free them for the next step.
    fs.rmSync(dir, { recursive: true, force: true });
    console.log(`WEB-OK ${name}`);
}

main().then(
    () => process.exit(0),
    (error) => {
        console.log(`WEB-BAD ${process.argv[2]}: ${error.stack}`);
        process.exit(1);
    },
);
