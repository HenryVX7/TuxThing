import { createConnection } from "node:net";

const ALIGN = { y: 1, b: 4, n: 2, q: 2, i: 4, u: 4, x: 8, t: 8, d: 8, s: 4, o: 4, g: 1, v: 1, a: 4, "(": 8, "{": 8, h: 4 };
const METHOD_CALL = 1;
const METHOD_RETURN = 2;
const ERROR = 3;
const NO_REPLY_EXPECTED = 1;
const FIELD = { path: 1, interface: 2, member: 3, error: 4, replySerial: 5, destination: 6, sender: 7, signature: 8 };
const FIELD_TYPE = { 1: "o", 2: "s", 3: "s", 4: "s", 5: "u", 6: "s", 7: "s", 8: "g" };
const BUS = { destination: "org.freedesktop.DBus", path: "/org/freedesktop/DBus", interface: "org.freedesktop.DBus" };

export function parseSignature(signature) {
  let at = 0;
  const one = () => {
    const start = at;
    const code = signature[at++];
    let type;
    if (code === "a") type = { code, element: one() };
    else if (code === "(" || code === "{") {
      const fields = [];
      while (signature[at] !== (code === "(" ? ")" : "}")) {
        if (at >= signature.length) throw new Error(`bad signature ${signature}`);
        fields.push(one());
      }
      at++;
      type = { code, fields };
    } else if (code in ALIGN) type = { code };
    else throw new Error(`unsupported type ${code} in ${signature}`);
    type.text = signature.slice(start, at);
    return type;
  };
  const types = [];
  while (at < signature.length) types.push(one());
  return types;
}

class Writer {
  constructor() {
    this.buffer = Buffer.alloc(256);
    this.length = 0;
  }

  reserve(count) {
    if (this.length + count <= this.buffer.length) return;
    const next = Buffer.alloc(Math.max(this.buffer.length * 2, this.length + count));
    this.buffer.copy(next, 0, 0, this.length);
    this.buffer = next;
  }

  align(size) {
    const pad = (size - (this.length % size)) % size;
    this.reserve(pad);
    this.buffer.fill(0, this.length, this.length + pad);
    this.length += pad;
  }

  put(size, write) {
    this.align(size);
    this.reserve(size);
    write(this.length);
    this.length += size;
  }

  string(text, lengthSize) {
    const bytes = Buffer.from(text, "utf8");
    if (lengthSize === 1) this.put(1, (at) => this.buffer.writeUInt8(bytes.length, at));
    else this.put(4, (at) => this.buffer.writeUInt32LE(bytes.length, at));
    this.reserve(bytes.length + 1);
    bytes.copy(this.buffer, this.length);
    this.buffer[this.length + bytes.length] = 0;
    this.length += bytes.length + 1;
  }

  value(type, value) {
    switch (type.code) {
      case "y":
        return this.put(1, (at) => this.buffer.writeUInt8(value, at));
      case "b":
        return this.put(4, (at) => this.buffer.writeUInt32LE(value ? 1 : 0, at));
      case "n":
        return this.put(2, (at) => this.buffer.writeInt16LE(value, at));
      case "q":
        return this.put(2, (at) => this.buffer.writeUInt16LE(value, at));
      case "i":
        return this.put(4, (at) => this.buffer.writeInt32LE(value, at));
      case "u":
      case "h":
        return this.put(4, (at) => this.buffer.writeUInt32LE(value, at));
      case "x":
        return this.put(8, (at) => this.buffer.writeBigInt64LE(BigInt(value), at));
      case "t":
        return this.put(8, (at) => this.buffer.writeBigUInt64LE(BigInt(value), at));
      case "d":
        return this.put(8, (at) => this.buffer.writeDoubleLE(value, at));
      case "s":
      case "o":
        return this.string(value, 4);
      case "g":
        return this.string(value, 1);
      case "v": {
        const [signature, inner] = value;
        const [innerType] = parseSignature(signature);
        this.string(signature, 1);
        return this.value(innerType, inner);
      }
      case "a": {
        this.align(4);
        const lengthAt = this.length;
        this.put(4, () => {});
        this.align(ALIGN[type.element.code]);
        const start = this.length;
        const items = type.element.code === "{" && !Array.isArray(value) ? Object.entries(value) : value;
        for (const item of items) this.value(type.element, item);
        this.buffer.writeUInt32LE(this.length - start, lengthAt);
        return;
      }
      case "(":
      case "{":
        this.align(8);
        type.fields.forEach((field, index) => this.value(field, value[index]));
        return;
      default:
        throw new Error(`cannot write ${type.code}`);
    }
  }
}

class Reader {
  constructor(buffer, at) {
    this.buffer = buffer;
    this.at = at;
  }

  align(size) {
    this.at += (size - (this.at % size)) % size;
  }

  take(size, read) {
    this.align(size);
    const value = read(this.at);
    this.at += size;
    return value;
  }

  string(lengthSize) {
    const length = lengthSize === 1 ? this.take(1, (at) => this.buffer.readUInt8(at)) : this.take(4, (at) => this.buffer.readUInt32LE(at));
    const text = this.buffer.toString("utf8", this.at, this.at + length);
    this.at += length + 1;
    return text;
  }

  value(type) {
    switch (type.code) {
      case "y":
        return this.take(1, (at) => this.buffer.readUInt8(at));
      case "b":
        return this.take(4, (at) => this.buffer.readUInt32LE(at)) !== 0;
      case "n":
        return this.take(2, (at) => this.buffer.readInt16LE(at));
      case "q":
        return this.take(2, (at) => this.buffer.readUInt16LE(at));
      case "i":
        return this.take(4, (at) => this.buffer.readInt32LE(at));
      case "u":
      case "h":
        return this.take(4, (at) => this.buffer.readUInt32LE(at));
      case "x":
        return Number(this.take(8, (at) => this.buffer.readBigInt64LE(at)));
      case "t":
        return Number(this.take(8, (at) => this.buffer.readBigUInt64LE(at)));
      case "d":
        return this.take(8, (at) => this.buffer.readDoubleLE(at));
      case "s":
      case "o":
        return this.string(4);
      case "g":
        return this.string(1);
      case "v": {
        const signature = this.string(1);
        return [signature, this.value(parseSignature(signature)[0])];
      }
      case "a": {
        const length = this.take(4, (at) => this.buffer.readUInt32LE(at));
        this.align(ALIGN[type.element.code]);
        const end = this.at + length;
        const items = [];
        while (this.at < end) items.push(this.value(type.element));
        return items;
      }
      case "(":
      case "{":
        this.align(8);
        return type.fields.map((field) => this.value(field));
      default:
        throw new Error(`cannot read ${type.code}`);
    }
  }
}

function encode({ type, flags = 0, serial, fields, signature = "", body = [] }) {
  const payload = new Writer();
  parseSignature(signature).forEach((bodyType, index) => payload.value(bodyType, body[index]));
  const header = new Writer();
  for (const byte of ["l".charCodeAt(0), type, flags, 1]) header.value({ code: "y" }, byte);
  header.value({ code: "u" }, payload.length);
  header.value({ code: "u" }, serial);
  const entries = Object.entries({ ...fields, ...(signature ? { signature } : {}) })
    .filter(([, value]) => value !== undefined)
    .map(([name, value]) => [FIELD[name], [FIELD_TYPE[FIELD[name]], value]]);
  header.value(parseSignature("a(yv)")[0], entries);
  header.align(8);
  return Buffer.concat([header.buffer.subarray(0, header.length), payload.buffer.subarray(0, payload.length)]);
}

function messageLength(buffer) {
  if (buffer.length < 16) return null;
  if (buffer[0] !== "l".charCodeAt(0)) throw new Error("only little-endian D-Bus messages are supported");
  const fieldsEnd = 16 + buffer.readUInt32LE(12);
  const total = fieldsEnd + ((8 - (fieldsEnd % 8)) % 8) + buffer.readUInt32LE(4);
  return buffer.length >= total ? total : null;
}

function decode(buffer) {
  const reader = new Reader(buffer, 12);
  const fields = {};
  const names = Object.fromEntries(Object.entries(FIELD).map(([name, code]) => [code, name]));
  for (const [code, [, value]] of reader.value(parseSignature("a(yv)")[0])) {
    if (names[code]) fields[names[code]] = value;
  }
  reader.align(8);
  const signature = fields.signature ?? "";
  const body = parseSignature(signature).map((type) => reader.value(type));
  return { type: buffer[1], flags: buffer[2], serial: buffer.readUInt32LE(8), ...fields, signature, body };
}

function socketPath(address) {
  for (const entry of address.split(";")) {
    if (!entry.startsWith("unix:")) continue;
    const options = Object.fromEntries(entry.slice(5).split(",").map((pair) => pair.split("=")));
    if (options.path) return decodeURIComponent(options.path);
    if (options.abstract) return `\0${decodeURIComponent(options.abstract)}`;
  }
  throw new Error(`no unix socket in D-Bus address ${address}`);
}

export class DBusError extends Error {
  constructor(name, message) {
    super(message);
    this.name = name;
  }
}

export class Bus {
  static async connect(address = process.env.DBUS_SESSION_BUS_ADDRESS) {
    const socket = createConnection(socketPath(address));
    await new Promise((done, fail) => {
      socket.once("connect", done);
      socket.once("error", fail);
    });
    const uid = Buffer.from(String(process.getuid())).toString("hex");
    socket.write(`\0AUTH EXTERNAL ${uid}\r\n`);
    const line = await new Promise((done, fail) => {
      let text = "";
      const onData = (chunk) => {
        text += chunk.toString("latin1");
        const end = text.indexOf("\r\n");
        if (end < 0) return;
        socket.off("data", onData);
        done(text.slice(0, end));
      };
      socket.on("data", onData);
      socket.once("error", fail);
    });
    if (!line.startsWith("OK ")) throw new Error(`D-Bus authentication failed: ${line}`);
    socket.write("BEGIN\r\n");
    const bus = new Bus(socket);
    [bus.name] = await bus.call({ ...BUS, member: "Hello" });
    return bus;
  }

  constructor(socket) {
    this.socket = socket;
    this.serial = 0;
    this.pending = new Map();
    this.objects = new Map();
    this.closed = new Promise((done) => socket.once("close", done));
    let buffered = Buffer.alloc(0);
    socket.on("data", (chunk) => {
      buffered = Buffer.concat([buffered, chunk]);
      for (let length = messageLength(buffered); length !== null; length = messageLength(buffered)) {
        const message = decode(buffered.subarray(0, length));
        buffered = buffered.subarray(length);
        this.receive(message);
      }
    });
    socket.on("close", () => {
      for (const { fail } of this.pending.values()) fail(new Error("D-Bus connection closed"));
      this.pending.clear();
    });
  }

  send(message) {
    const serial = ++this.serial;
    this.socket.write(encode({ ...message, serial }));
    return serial;
  }

  call({ destination, path, interface: iface, member, signature = "", body = [] }) {
    return new Promise((done, fail) => {
      const serial = this.send({ type: METHOD_CALL, fields: { destination, path, interface: iface, member }, signature, body });
      this.pending.set(serial, { done, fail });
    });
  }

  callBus(member, signature = "", body = []) {
    return this.call({ ...BUS, member, signature, body });
  }

  async requestName(name) {
    const [reply] = await this.callBus("RequestName", "su", [name, 4]);
    if (reply !== 1) throw new Error(`could not own ${name} (reply ${reply})`);
  }

  async listNames() {
    const [names] = await this.callBus("ListNames");
    return names;
  }

  export(path, handler) {
    this.objects.set(path, handler);
  }

  receive(message) {
    if (message.type === METHOD_RETURN || message.type === ERROR) {
      const waiter = this.pending.get(message.replySerial);
      if (!waiter) return;
      this.pending.delete(message.replySerial);
      if (message.type === METHOD_RETURN) waiter.done(message.body);
      else waiter.fail(new DBusError(message.error, String(message.body[0] ?? message.error)));
      return;
    }
    if (message.type !== METHOD_CALL) return;
    let reply;
    try {
      const handler = this.objects.get(message.path);
      if (!handler) throw new DBusError("org.freedesktop.DBus.Error.UnknownObject", `no object at ${message.path}`);
      reply = { type: METHOD_RETURN, ...handler(message) };
    } catch (error) {
      const name = error instanceof DBusError ? error.name : "org.freedesktop.DBus.Error.Failed";
      reply = { type: ERROR, error: name, signature: "s", body: [error.message] };
    }
    if (message.flags & NO_REPLY_EXPECTED) return;
    const { type, error, signature = "", body = [] } = reply;
    this.send({ type, fields: { replySerial: message.serial, destination: message.sender, error }, signature, body });
  }

  close() {
    this.socket.end();
  }
}
