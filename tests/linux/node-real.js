// What real programs ask of Node.js on IRON OS: servers, processes, threads,
// files, crypto and, when `npm.tar` is next to this file, npm itself.
// One line per check, then `REAL-NODE passed/total`. `node node-real.js http`
// runs a single check.
const assert = require('assert');
const child = require('child_process');
const fs = require('fs');
const fsp = require('fs/promises');
const http = require('http');
const net = require('net');
const os = require('os');
const path = require('path');
const { once } = require('events');

const node = process.execPath;
const LIMIT_MS = 60_000;
const npmArchive = path.join(__dirname, 'npm.tar');

function run(program, args, options = {}) {
    const result = child.spawnSync(program, args, { encoding: 'utf8', ...options });
    if (result.error) throw result.error;
    assert.strictEqual(result.status, 0, result.stderr);
    return result.stdout;
}

const checks = {
    async spawn() {
        assert.strictEqual(run(node, ['-p', '6*7']), '42\n');
        const cat = child.spawn('cat');
        let text = '';
        cat.stdout.on('data', (data) => (text += data));
        cat.stdin.end('pipe');
        await once(cat, 'close');
        assert.strictEqual(text, 'pipe');
        const shell = child.spawnSync('echo hola | cat; exit 3', { shell: true });
        assert.strictEqual(shell.stdout.toString(), 'hola\n');
        assert.strictEqual(shell.status, 3);
    },

    async fork() {
        const worker = child.fork(__filename, ['--child']);
        worker.send({ n: 20 });
        const [message] = await once(worker, 'message');
        worker.kill();
        assert.strictEqual(message.n, 21);
    },

    async cluster() {
        const program = `
            const cluster = require('cluster'), http = require('http');
            if (cluster.isPrimary) {
                const worker = cluster.fork();
                worker.on('listening', async (address) => {
                    const reply = await fetch('http://127.0.0.1:' + address.port);
                    console.log(await reply.text());
                    worker.kill();
                    process.exit();
                });
            } else {
                http.createServer((_, reply) => reply.end('worker')).listen(3111, '127.0.0.1');
            }`;
        fs.writeFileSync('/tmp/cluster.js', program);
        assert.strictEqual(run(node, ['/tmp/cluster.js']), 'worker\n');
    },

    async http() {
        const server = http.createServer((request, reply) => {
            let size = 0;
            request.on('data', (data) => (size += data.length));
            request.on('end', () => reply.end(request.method + size));
        });
        // Without an address Node listens on `::`, for IPv4 clients too.
        server.listen(0);
        await once(server, 'listening');
        const url = `http://localhost:${server.address().port}/`;
        const replies = await Promise.all(
            Array.from({ length: 20 }, async (_, i) => {
                const reply = await fetch(url, { method: 'POST', body: 'x'.repeat(i * 5000) });
                return reply.text();
            }),
        );
        server.closeAllConnections();
        server.close();
        replies.forEach((text, i) => assert.strictEqual(text, 'POST' + i * 5000));
    },

    async unix_socket() {
        const server = net.createServer((socket) => socket.pipe(socket)).listen('/tmp/node.sock');
        await once(server, 'listening');
        const client = net.connect('/tmp/node.sock');
        client.write('hi');
        const [data] = await once(client, 'data');
        client.destroy();
        server.close();
        assert.strictEqual(data.toString(), 'hi');
    },

    async udp() {
        const socket = require('dgram').createSocket('udp4');
        socket.bind(0, '127.0.0.1');
        await once(socket, 'listening');
        socket.send('hey', socket.address().port, '127.0.0.1');
        const [data] = await once(socket, 'message');
        socket.close();
        assert.strictEqual(data.toString(), 'hey');
    },

    async files() {
        await fsp.mkdir('/tmp/d/a/b', { recursive: true });
        await fsp.writeFile('/tmp/d/a/b/c', 'x'.repeat(300_000));
        await fsp.cp('/tmp/d/a', '/tmp/d/copy', { recursive: true });
        await fsp.symlink('a', '/tmp/d/link');
        await fsp.utimes('/tmp/d/a/b/c', 5, 6);
        const stat = await fsp.stat('/tmp/d/link/b/c');
        assert.deepStrictEqual([stat.size, stat.mtimeMs], [300_000, 6000]);
        assert.strictEqual((await fsp.readdir('/tmp/d', { recursive: true })).length, 9);
        const file = await fsp.open('/tmp/d/new', 'w+');
        await file.writev([Buffer.from('one'), Buffer.from('two')], 4);
        await file.close();
        assert.strictEqual(await fsp.readFile('/tmp/d/new', 'latin1'), '\0\0\0\0onetwo');
    },

    async streams() {
        const { createGzip, createGunzip } = require('zlib');
        const { pipeline } = require('stream/promises');
        const data = Buffer.alloc(4_000_000, 'abc');
        fs.writeFileSync('/tmp/big', data);
        await pipeline(
            fs.createReadStream('/tmp/big'),
            createGzip(),
            createGunzip(),
            fs.createWriteStream('/tmp/big2'),
        );
        assert(fs.readFileSync('/tmp/big2').equals(data));
    },

    async watch() {
        fs.mkdirSync('/tmp/watched');
        const watcher = fs.watch('/tmp/watched');
        setTimeout(() => fs.writeFileSync('/tmp/watched/a', '1'), 50);
        const [, name] = await once(watcher, 'change');
        watcher.close();
        assert.strictEqual(name, 'a');
    },

    async modules() {
        fs.mkdirSync('/tmp/m/node_modules/p', { recursive: true });
        fs.writeFileSync('/tmp/m/node_modules/p/package.json', '{"type":"module","exports":"./i.js"}');
        fs.writeFileSync('/tmp/m/node_modules/p/i.js', 'export default await Promise.resolve(7)');
        fs.writeFileSync('/tmp/m/x.mjs', 'export { default } from "p"');
        assert.strictEqual((await import('/tmp/m/x.mjs')).default, 7);
    },

    async typescript() {
        fs.writeFileSync('/tmp/t.ts', 'const n: number = 4; console.log(n as number)');
        assert.strictEqual(run(node, ['/tmp/t.ts']), '4\n');
    },

    async workers() {
        const { Worker } = require('worker_threads');
        const program = `
            const { parentPort, workerData } = require('worker_threads');
            let sum = 0;
            for (let i = 0; i < 1e6; i++) sum += i % workerData;
            parentPort.postMessage(sum);`;
        const sums = await Promise.all(
            [1, 2, 3, 4].map(async (workerData) => {
                const [sum] = await once(new Worker(program, { eval: true, workerData }), 'message');
                return sum;
            }),
        );
        assert.deepStrictEqual(sums, [0, 500_000, 999_999, 1_500_000]);
    },

    async signals() {
        setImmediate(() => process.kill(process.pid, 'SIGUSR2'));
        await once(process, 'SIGUSR2');
        const sleeper = child.spawn('sleep', ['30']);
        await once(sleeper, 'spawn');
        sleeper.kill('SIGTERM');
        assert.deepStrictEqual(await once(sleeper, 'exit'), [null, 'SIGTERM']);
    },

    async crypto() {
        const crypto = require('crypto');
        const { publicKey, privateKey } = crypto.generateKeyPairSync('ec', { namedCurve: 'P-256' });
        const signature = crypto.sign('sha256', 'text', privateKey);
        assert(crypto.verify('sha256', 'text', publicKey, signature));
    },

    async sqlite() {
        const { DatabaseSync } = require('node:sqlite');
        const database = new DatabaseSync('/tmp/node.db');
        database.exec('create table t(a); insert into t values (7)');
        assert.strictEqual(database.prepare('select a from t').get().a, 7);
        database.close();
    },

    async test_runner() {
        fs.writeFileSync('/tmp/a.test.js', 'require("node:test")("t", () => {})');
        run(node, ['--test', '/tmp/a.test.js']);
    },

    async system() {
        assert(os.cpus().length > 0 && os.totalmem() > os.freemem() && os.hostname());
        assert.strictEqual(os.userInfo().uid, process.getuid());
        assert(os.networkInterfaces().lo && process.memoryUsage().rss > 0);
    },
};

if (fs.existsSync(npmArchive)) {
    // Packs a package, installs it without a network and runs its program.
    checks.npm = async () => {
        for (const directory of ['npm', 'home', 'lib', 'app']) fs.mkdirSync('/tmp/npm/' + directory, { recursive: true });
        run('tar', ['xf', npmArchive], { cwd: '/tmp/npm/npm' });
        fs.writeFileSync('/tmp/npm/lib/package.json', '{"name":"saluda","version":"1.0.0","bin":{"saluda":"b.js"}}');
        fs.writeFileSync('/tmp/npm/lib/index.js', 'module.exports = () => "hola"');
        fs.writeFileSync('/tmp/npm/lib/b.js', '#!/usr/bin/env node\nconsole.log(require("./index.js")())');
        fs.writeFileSync('/tmp/npm/app/package.json', '{"scripts":{"start":"node main.js && saluda"}}');
        fs.writeFileSync('/tmp/npm/app/main.js', 'console.log(require("saluda")())');
        const env = { ...process.env, HOME: '/tmp/npm/home', npm_config_audit: 'false', npm_config_update_notifier: 'false' };
        const npm = (...args) => run(node, ['/tmp/npm/npm/node_modules/npm/bin/npm-cli.js', ...args], { cwd: '/tmp/npm/app', env });
        npm('pack', '../lib');
        npm('install', '--offline', './saluda-1.0.0.tgz');
        assert.match(npm('run', 'start'), /hola\nhola\n$/);
    };
}

async function main(only) {
    const names = Object.keys(checks).filter((name) => !only || only === name);
    let passed = 0;
    for (const name of names) {
        let timer;
        const late = new Promise((_, reject) => {
            timer = setTimeout(() => reject(new Error('timeout')), LIMIT_MS);
        });
        try {
            await Promise.race([checks[name](), late]);
            passed++;
            console.log('OK ' + name);
        } catch (error) {
            console.log('BAD ' + name + ' ' + (error.stack || error));
        }
        clearTimeout(timer);
    }
    console.log(`REAL-NODE ${passed}/${names.length}`);
    process.exit(passed === names.length ? 0 : 1);
}

if (process.argv[2] === '--child') {
    process.on('message', ({ n }) => process.send({ n: n + 1 }));
} else {
    main(process.argv[2]);
}
