const fs = require('fs');
require('./reference-lz4.js');
const [mode, input, output] = process.argv.slice(2);
const data = new Uint8Array(fs.readFileSync(input));
const out = mode === 'unwrap' ? global.XtcLZ4.unwrapXtcz(data) : global.XtcLZ4.wrapXtcz(data);
fs.writeFileSync(output, Buffer.from(out));
