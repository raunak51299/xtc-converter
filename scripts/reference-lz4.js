// XTCZ: an XTC/XTCH file wrapped in LZ4 block compression, read by Xteink
// firmware 5.1.6+ (it unpacks it back to the plain file on first open).
//
//   "XTZ4" | u32 LE uncompressed size | u32 LE block size (4096)
//   then per 4096-byte block of the original file:
//     u32 LE descriptor — bit 31 set: the block is stored raw, and the low
//                         31 bits are its length; clear: an LZ4 block of
//                         that many bytes follows
//     the block's bytes
//
// No terminator after the last block — same as the format's own reference
// encoders; decoders stop once they've produced the declared uncompressed
// size.
//
// The LZ4 part is the standard LZ4 *block* format (no frame header), each
// block compressed independently. Self-contained, no dependencies.

(function (global) {
'use strict';

var XTCZ_BLOCK_SIZE = 4096;
var MIN_MATCH = 4;
var LAST_LITERALS = 5; // the format's own rule: a block's last 5 bytes are always literals
var MF_LIMIT = 12;     // ...and no match may start in its last 12
var MAX_OFFSET = 65535;
var HASH_LOG = 12;

function compressBound(n) {
  return n + ((n / 255) | 0) + 16;
}

function read32(a, i) {
  return a[i] | (a[i + 1] << 8) | (a[i + 2] << 16) | (a[i + 3] << 24);
}

function hash32(v) {
  return Math.imul(v, 2654435761) >>> (32 - HASH_LOG);
}

function writeLength(dst, op, len) {
  while (len >= 255) { dst[op++] = 255; len -= 255; }
  dst[op++] = len;
  return op;
}

// Compresses src[start, start+len) into dst (from 0) as one LZ4 block;
// returns its size. `table` maps a hash of 4 bytes to their last position
// in `src`: positions are absolute, so entries left over from earlier
// blocks (any position < start) are simply ignored, never cleared.
function compressBlock(src, start, len, dst, table) {
  var end = start + len;
  var mfLimit = end - MF_LIMIT;
  var matchLimit = end - LAST_LITERALS;
  var anchor = start, ip = start, op = 0;

  if (len >= MF_LIMIT + 1) {
    var misses = 0;
    while (ip < mfLimit) {
      var seq = read32(src, ip);
      var h = hash32(seq);
      var ref = table[h];
      table[h] = ip;
      if (ref < start || ip - ref > MAX_OFFSET || read32(src, ref) !== seq) {
        // LZ4's own acceleration: skip ahead faster through data that
        // keeps not matching.
        ip += 1 + (misses++ >> 6);
        continue;
      }
      misses = 0;
      var mlen = MIN_MATCH;
      while (ip + mlen < matchLimit && src[ip + mlen] === src[ref + mlen]) mlen++;
      // ...and backwards, into the pending literals (as the reference
      // encoder does — a few % smaller files).
      while (ip > anchor && ref > start && src[ip - 1] === src[ref - 1]) { ip--; ref--; mlen++; }

      var litLen = ip - anchor;
      var token = op++;
      if (litLen >= 15) { dst[token] = 0xF0; op = writeLength(dst, op, litLen - 15); }
      else dst[token] = litLen << 4;
      for (var k = 0; k < litLen; k++) dst[op++] = src[anchor + k];
      var offset = ip - ref;
      dst[op++] = offset & 255;
      dst[op++] = offset >>> 8;
      var ml = mlen - MIN_MATCH;
      if (ml >= 15) { dst[token] |= 15; op = writeLength(dst, op, ml - 15); }
      else dst[token] |= ml;

      ip += mlen;
      anchor = ip;
      // Like the reference encoder: also remember the position just before
      // the match's end, so the next search can find matches starting there.
      if (ip - 2 >= start) table[hash32(read32(src, ip - 2))] = ip - 2;
    }
  }

  var lastLen = end - anchor;
  var lastToken = op++;
  if (lastLen >= 15) { dst[lastToken] = 0xF0; op = writeLength(dst, op, lastLen - 15); }
  else dst[lastToken] = lastLen << 4;
  for (var j = 0; j < lastLen; j++) dst[op++] = src[anchor + j];
  return op;
}

// Decodes one LZ4 block (src[start, start+len)) into dst at dstPos;
// returns the new dstPos. Throws on malformed input.
function decompressBlock(src, start, len, dst, dstPos) {
  var ip = start, end = start + len, op = dstPos;
  while (ip < end) {
    var token = src[ip++];
    var litLen = token >>> 4;
    if (litLen === 15) { var b; do { b = src[ip++]; litLen += b; } while (b === 255); }
    if (ip + litLen > end || op + litLen > dst.length) throw new Error('LZ4: literals out of bounds');
    for (var k = 0; k < litLen; k++) dst[op++] = src[ip++];
    if (ip >= end) break; // the last sequence is literals only
    var offset = src[ip] | (src[ip + 1] << 8);
    ip += 2;
    if (offset === 0 || offset > op - dstPos) throw new Error('LZ4: bad match offset');
    var mlen = (token & 15);
    if (mlen === 15) { var c; do { c = src[ip++]; mlen += c; } while (c === 255); }
    mlen += MIN_MATCH;
    if (op + mlen > dst.length) throw new Error('LZ4: match out of bounds');
    var ref = op - offset;
    for (var m = 0; m < mlen; m++) dst[op++] = dst[ref + m]; // byte by byte: matches may overlap
  }
  return op;
}

// XTC/XTCH bytes -> XTCZ bytes.
function wrapXtcz(data) {
  var total = data.length;
  var blocks = Math.ceil(total / XTCZ_BLOCK_SIZE);
  var out = new Uint8Array(12 + blocks * (4 + compressBound(XTCZ_BLOCK_SIZE)));
  var view = new DataView(out.buffer);
  out[0] = 0x58; out[1] = 0x54; out[2] = 0x5A; out[3] = 0x34; // "XTZ4"
  view.setUint32(4, total, true);
  view.setUint32(8, XTCZ_BLOCK_SIZE, true);
  var op = 12;
  var table = new Int32Array(1 << HASH_LOG).fill(-1);
  var scratch = new Uint8Array(compressBound(XTCZ_BLOCK_SIZE));
  for (var pos = 0; pos < total; pos += XTCZ_BLOCK_SIZE) {
    var len = Math.min(XTCZ_BLOCK_SIZE, total - pos);
    var clen = compressBlock(data, pos, len, scratch, table);
    if (clen > 0 && clen < len) {
      view.setUint32(op, clen, true);
      out.set(scratch.subarray(0, clen), op + 4);
      op += 4 + clen;
    } else {
      view.setUint32(op, (0x80000000 | len) >>> 0, true); // didn't shrink: stored raw
      out.set(data.subarray(pos, pos + len), op + 4);
      op += 4 + len;
    }
  }
  return out.slice(0, op);
}

// XTCZ bytes -> the original XTC/XTCH bytes.
function unwrapXtcz(data) {
  if (data.length < 12 || data[0] !== 0x58 || data[1] !== 0x54 || data[2] !== 0x5A || data[3] !== 0x34) {
    throw new Error('Not an XTCZ file (no XTZ4 header)');
  }
  var view = new DataView(data.buffer, data.byteOffset, data.byteLength);
  var total = view.getUint32(4, true);
  var out = new Uint8Array(total);
  var ip = 12, op = 0;
  while (op < total) {
    if (ip + 4 > data.length) throw new Error('XTCZ: truncated');
    var desc = view.getUint32(ip, true);
    ip += 4;
    var size = desc & 0x7FFFFFFF;
    if (ip + size > data.length) throw new Error('XTCZ: block out of bounds');
    if (desc >>> 31) { out.set(data.subarray(ip, ip + size), op); op += size; }
    else op = decompressBlock(data, ip, size, out, op);
    ip += size;
  }
  return out;
}

global.XtcLZ4 = {
  XTCZ_BLOCK_SIZE: XTCZ_BLOCK_SIZE,
  compressBound: compressBound,
  compressBlock: compressBlock,
  decompressBlock: decompressBlock,
  wrapXtcz: wrapXtcz,
  unwrapXtcz: unwrapXtcz
};
})(typeof window !== 'undefined' ? window : globalThis);
