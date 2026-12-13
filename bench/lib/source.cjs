'use strict';
// Builds the source player (bench/source/BenchSource.cs) with the C#
// compiler that is part of Windows, so nothing has to be installed.

const { createHash } = require('node:crypto');
const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');

const SOURCE = path.resolve(__dirname, '../source/BenchSource.cs');

function compiler() {
    const csc = path.join(process.env.WINDIR || 'C:\\Windows', 'Microsoft.NET', 'Framework64', 'v4.0.30319', 'csc.exe');
    if (!fs.existsSync(csc)) throw new Error(`The .NET Framework C# compiler is missing: ${csc}`);
    return csc;
}

// Returns the player's path, compiling it when the source changed.
function build(cacheDir) {
    const sha256 = createHash('sha256').update(fs.readFileSync(SOURCE)).digest('hex');
    const dir = path.join(cacheDir, `source-${sha256.slice(0, 12)}`);
    const exe = path.join(dir, 'BenchSource.exe');
    if (!fs.existsSync(exe)) {
        fs.mkdirSync(dir, { recursive: true });
        try {
            execFileSync(compiler(), ['-nologo', '-optimize+', '-platform:x64', '-target:exe', `-out:${exe}`, SOURCE],
                { windowsHide: true, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
        } catch (error) {
            throw new Error(`Compiling BenchSource.cs failed:\n${error.stdout || ''}${error.stderr || ''}`);
        }
    }
    return exe;
}

function sha256() {
    return createHash('sha256').update(fs.readFileSync(SOURCE)).digest('hex');
}

module.exports = { build, sha256 };
