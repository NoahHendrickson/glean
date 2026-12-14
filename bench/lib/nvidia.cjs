'use strict';
// NVIDIA's side of the PC: nvidia-smi for the card's counters, and the
// NVIDIA app's own local agent for Instant Replay (the optional comparison
// recorder). The agent is the MCP server the NVIDIA app installs; it is
// spoken to directly over stdio and nothing is registered or persisted.

const { spawn, execFileSync } = require('node:child_process');
const { createInterface } = require('node:readline');
const fs = require('node:fs');
const path = require('node:path');

const AGENT = path.join(process.env.ProgramFiles || 'C:\\Program Files', 'NVIDIA Corporation', 'NVIDIA app', 'McpServer', 'NvAppMcpServer.exe');

const FIELDS = ['utilization.gpu', 'utilization.encoder', 'encoder.stats.sessionCount', 'encoder.stats.averageFps',
    'memory.used', 'power.draw', 'temperature.gpu', 'clocks.current.graphics'];
const HEADER = 'utcMs,gpuPct,encoderPct,sessions,encoderFps,memoryMiB,powerW,tempC,clockMHz';

function query(fields, gpu = 0) {
    return execFileSync('nvidia-smi', ['-i', String(gpu), `--query-gpu=${fields.join(',')}`, '--format=csv,noheader,nounits'],
        { encoding: 'utf8', windowsHide: true }).trim().split(/,\s*/);
}

function card(gpu = 0) {
    const [name, driver] = query(['name', 'driver_version'], gpu);
    return { name, driver };
}

// The programs holding a video encoder session, by process:
// [{ pid, name, codec }]. nvidia-smi prints the list and then repeats it
// until stopped, so it is stopped once the first copy has arrived.
function encoderProcesses(gpu = 0) {
    return new Promise(resolve => {
        const child = spawn('nvidia-smi', ['encodersessions', '-i', String(gpu)], { windowsHide: true, stdio: ['ignore', 'pipe', 'ignore'] });
        let text = '';
        let timer = setTimeout(() => child.kill(), 4000);
        child.stdout.on('data', chunk => {
            text += chunk;
            clearTimeout(timer);
            timer = setTimeout(() => child.kill(), 300);
        });
        child.on('error', () => resolve([]));
        child.on('close', () => {
            clearTimeout(timer);
            const seen = new Map();
            for (const line of text.split(/\r?\n/)) {
                const match = /^\s*\d+\s+\d+\s+(\d+)\s+(\S+)\s+\d+\s+\d+/.exec(line);
                if (match && !seen.has(Number(match[1]))) seen.set(Number(match[1]), match[2]);
            }
            resolve([...seen].map(([pid, codec]) => ({ pid, codec, name: processName(pid) })));
        });
    });
}

function processName(pid) {
    try {
        const row = execFileSync('tasklist', ['/FI', `PID eq ${pid}`, '/FO', 'CSV', '/NH'], { encoding: 'utf8', windowsHide: true });
        const match = /^"([^"]+)"/.exec(row.trim());
        return match ? match[1] : null;
    } catch {
        return null;
    }
}

const describeProcesses = list => list.map(entry => `${entry.name || 'a program'} (process ${entry.pid})`).join(', ');

const encoderSessions = (gpu = 0) => Number(query(['encoder.stats.sessionCount'], gpu)[0]);
const utilization = (gpu = 0) => Number(query(['utilization.gpu'], gpu)[0]);

// Logs the card's counters to `file` twice a second until `stop()`, and
// hands each reading to `onRow` as it arrives.
function sample(file, gpu = 0, onRow = null) {
    const out = fs.createWriteStream(file);
    out.write(HEADER + '\n');
    const child = spawn('nvidia-smi', ['-i', String(gpu), `--query-gpu=${FIELDS.join(',')}`, '--format=csv,noheader,nounits', '--loop-ms=500'],
        { windowsHide: true, stdio: ['ignore', 'pipe', 'ignore'] });
    createInterface({ input: child.stdout }).on('line', line => {
        const cells = line.split(/,\s*/).map(cell => (Number.isFinite(Number(cell)) ? cell.trim() : ''));
        if (cells.length !== FIELDS.length) return;
        out.write(`${Date.now()},${cells.join(',')}\n`);
        if (onRow) onRow({ gpuPct: Number(cells[0]), sessions: Number(cells[2]), powerW: Number(cells[5]), tempC: Number(cells[6]) });
    });
    // Settled from the start, so stopping a sampler that has already died
    // (a driver reset, say) returns at once.
    const closed = new Promise(resolve => {
        child.once('close', resolve);
        child.once('error', resolve);
    });
    return {
        stop: async () => {
            child.kill();
            await closed;
            await new Promise(resolve => out.end(resolve));
        },
    };
}

// One call to the NVIDIA app's agent. Resolves with its text reply.
function agent(tool, args) {
    return new Promise((resolve, reject) => {
        if (!fs.existsSync(AGENT)) {
            reject(new Error(`The NVIDIA app's agent is not installed (${AGENT})`));
            return;
        }
        const server = spawn(AGENT, [], { windowsHide: true, cwd: path.dirname(AGENT) });
        const send = (method, params, id) => server.stdin.write(JSON.stringify({ jsonrpc: '2.0', method, params, id }) + '\n');
        const timeout = setTimeout(() => { server.kill(); reject(new Error('The NVIDIA app did not answer')); }, 20000);
        server.on('error', reject);
        // An agent that exits early breaks the pipe under these writes; that
        // would end Node mid-run. Its exit is what gets reported (after an
        // answer, the rejection below does nothing).
        server.stdin.on('error', () => { });
        server.on('close', () => { clearTimeout(timeout); reject(new Error('The NVIDIA app\'s agent exited without answering')); });
        createInterface({ input: server.stdout }).on('line', line => {
            let reply;
            try { reply = JSON.parse(line); } catch { return; }
            if (reply.id === 1 && reply.result) {
                send('notifications/initialized', {});
                send('tools/call', { name: tool, arguments: args }, 2);
            } else if (reply.id === 2 || reply.error) {
                clearTimeout(timeout);
                server.stdin.end();
                const text = reply.result && reply.result.content && reply.result.content[0] ? reply.result.content[0].text : JSON.stringify(reply.error);
                if (reply.result && !reply.result.isError) resolve(text);
                else reject(new Error(`NVIDIA app: ${text}`));
            }
        });
        send('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'reverie-bench', version: '1.0' } }, 1);
    });
}

async function instantReplayEnabled() {
    const status = await agent('nvapp_overlay_get_status', {});
    const match = /instantReplayEnabled:\s*(true|false)/.exec(status);
    if (!match) throw new Error(`Could not read the Instant Replay state from: ${status}`);
    return match[1] === 'true';
}

const setInstantReplay = enable => agent('nvapp_overlay_capture', { action: 'toggle_instant_replay', enable });
const saveInstantReplay = () => agent('nvapp_overlay_capture', { action: 'save_instant_replay' });

module.exports = { HEADER, card, encoderSessions, encoderProcesses, describeProcesses, utilization, sample, instantReplayEnabled, setInstantReplay, saveInstantReplay, AGENT };
