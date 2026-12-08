// Minimal Node.js program for the H9 harness: it exercises the V8 isolate,
// the event loop and the filesystem without needing network access.
process._rawDebug('NODE-RAW-OK');

const fs = require('fs');
const os = require('os');

let file = 'sin-archivo';
try {
    fs.writeFileSync('/tmp/node-h9.txt', 'iron');
    file = fs.readFileSync('/tmp/node-h9.txt', 'utf8');
} catch (error) {
    file = 'error: ' + error.message;
}

const timer = new Promise((resolve) => setTimeout(() => resolve('timer'), 25));

timer.then((value) => {
    console.log('NODE-JS-OK', process.version, os.platform(), file, value);
});
