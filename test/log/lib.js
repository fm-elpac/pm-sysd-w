// 日志写入压力测试的公共工具.
//
// 本文件只提供小工具: 进程运行, 数据库读取 (node:sqlite), 内存采样,
// 配置生成, 数字格式化. 场景定义在 scenarios.js, 运行逻辑在 stress.js.

"use strict";

const fs = require("fs");
const path = require("path");
const childProcess = require("child_process");
const readline = require("readline");
const { DatabaseSync } = require("node:sqlite");

const REPO_ROOT = path.resolve(__dirname, "..", "..");
const EMIT_JS = path.join(__dirname, "emit.js");

const GiB = 1024 * 1024 * 1024;

// 压力测试需要在配置中把日志文件上限设到足够大, 避免测试中途触发换文件与
// 清理, 让单个日志数据文件尽可能大. 单文件大小取 `SYSD_LOG_FILE_BYTE` 的
// 最大允许值 4GB, 日志总大小取 50GB.
const LOG_FILE_BYTE = 4 * GiB;
const LOG_TOTAL_BYTE = 50 * GiB;

// 服务输出结束后, 等待日志写入线程排空一段时间, 再优雅退出 init.
const DRAIN_MS = 1500;

// 内存采样默认间隔 (毫秒). Linux 直接读 /proc, 采样开销很小.
const DEFAULT_SAMPLE_MS = 200;

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

// 运行一个短命令, 返回 { code, stdout, stderr }.
function run(cmd, args, opts = {}) {
  return new Promise((resolve) => {
    const child = childProcess.spawn(cmd, args, {
      cwd: opts.cwd,
      env: opts.env,
      stdio: ["ignore", "pipe", "pipe"],
      windowsHide: true,
    });
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (d) => {
      stdout += d;
    });
    child.stderr.on("data", (d) => {
      stderr += d;
    });
    child.on("error", (e) => {
      resolve({ code: -1, stdout, stderr: String(e) });
    });
    child.on("close", (code) => {
      resolve({ code, stdout, stderr });
    });
  });
}

// 轮询等待 getter() 返回的文本中 (从 from 位置开始) 出现 pattern.
// 命中时返回 { found: true, time }, 超时返回 { found: false, time: null }.
async function waitForText(getter, pattern, timeoutMs, from = 0) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const text = getter();
    if (text.length > from) {
      const i = text.indexOf(pattern, from);
      if (i >= 0) {
        return { found: true, time: Date.now() };
      }
    }
    await sleep(5);
  }
  return { found: false, time: null };
}

// 运行一个长驻进程, 返回 { child, pid, stdout, stderr }.
//
// init 的 stderr 按行透传到本进程 stderr, 便于发现未处理的问题; 其中 `dropping
// log` 丢弃警告由 stress.js 单独统计, 不透传以免刷屏.
function spawnLong(cmd, args, opts = {}) {
  const child = childProcess.spawn(cmd, args, {
    cwd: opts.cwd,
    env: opts.env,
    stdio: ["ignore", "pipe", "pipe"],
    windowsHide: true,
  });
  let stdout = "";
  let stderr = "";
  let stderrLine = "";
  child.stdout.on("data", (d) => {
    stdout += d;
  });
  child.stderr.on("data", (d) => {
    stderr += d;
    stderrLine += d;
    let i;
    while ((i = stderrLine.indexOf("\n")) >= 0) {
      const line = stderrLine.slice(0, i);
      stderrLine = stderrLine.slice(i + 1);
      if (!line.includes("dropping log")) {
        process.stderr.write(line + "\n");
      }
    }
  });
  // `close` 在进程退出且其 stdio 管道关闭后触发. Windows 的 soft-reboot 会
  // 启动新进程并继承旧的 stdout/stderr 管道, 因此 `close` 会等到新进程也退出
  // 才触发, 比 `child.exitCode` (只反映旧进程) 更可靠.
  let closed = false;
  let closeCode = null;
  child.on("close", (code) => {
    closed = true;
    closeCode = code;
  });
  return {
    child,
    pid: child.pid,
    stdout: () => stdout,
    stderr: () => stderr,
    closed: () => closed,
    closeCode: () => closeCode,
  };
}

// 查找已编译的二进制, 优先 release.
function findBinary(name) {
  const exe = process.platform === "win32" ? ".exe" : "";
  for (
    const dir of [
      path.join(REPO_ROOT, "target", "release"),
      path.join(REPO_ROOT, "target", "debug"),
    ]
  ) {
    const p = path.join(dir, name + exe);
    if (fs.existsSync(p)) {
      return p;
    }
  }
  return null;
}

// 把路径转换为正斜杠形式. pm-tc 的 ExecStart 按空白切分且不支持引号,
// 因此命令与参数中不能出现空白或反斜杠; 正斜杠在 Windows 上同样可用.
function toPosix(p) {
  return p.split(path.sep).join("/");
}

// 生成 toml 基本字符串 (转义反斜杠与双引号).
function tomlStr(s) {
  return '"' + String(s).replace(/\\/g, "\\\\").replace(/"/g, '\\"') + '"';
}

// 把覆盖环境变量对象转换为可传给 child_process 的 env 对象.
//
// 若外部进程环境中已存在同名环境变量, 则优先使用外部值 (方便外部覆盖脚本
// 内置值), 并输出一行警告.
function buildEnv(overrides) {
  const env = { ...process.env };
  for (const [k, v] of Object.entries(overrides || {})) {
    if (Object.prototype.hasOwnProperty.call(process.env, k)) {
      console.warn(
        `warning: env ${k} already set (${
          process.env[k]
        }), using external value instead of ${v}`,
      );
      env[k] = process.env[k];
    } else {
      env[k] = String(v);
    }
  }
  return env;
}

// 生成一个 service 的 ExecStart 命令 argv.
// mode: full (全速) / rate (限速). rate 额外携带 rateBytesPerSec.
function execArgv(scenario, i, dir) {
  const marker = toPosix(path.join(dir, `done-${i}`));
  const argv = [
    "node",
    toPosix(EMIT_JS),
    scenario.mode,
    String(scenario.durationSec * 1000),
    String(scenario.lineBytes),
    `${scenario.name}-${i}`,
    marker,
  ];
  if (scenario.mode === "rate") {
    argv.push(String(scenario.rateBytesPerSec));
  }
  return argv;
}

// 生成一个场景的集中式配置, 返回 { confPath, dbPath, logDir }.
// 每个 service 使用 Type=simple (不重启), 并写入 Install.WantedBy =
// default.target, 供 enable 后 soft-reboot 自动启动.
// dbPath 指向日志数据库 (log 表所在文件), 供 readDbStats 读取.
// logDir 指向日志文件目录 (日志文件模式), 供 readFileStats 读取.
// opts.noIndex 为 true 时, 在 [env] 中写入 SYSD_DB_LOG_NO_INDEX = "1".
// opts.store 为 "file" 时, 在 [env] 中写入 SYSD_LOG_FILE_DIR = "logs",
// 启用日志文件模式 (禁用日志数据库).
function buildConfig(scenario, dir, opts = {}) {
  const store = opts.store || "db";
  const lines = [];
  lines.push("pm_tc = 1");
  lines.push("");
  lines.push("[env]");
  lines.push("SYSD_DB = " + tomlStr("stress.db"));
  lines.push("SYSD_DB_LOG = " + tomlStr("stress.log.db"));
  if (opts.noIndex) {
    lines.push("SYSD_DB_LOG_NO_INDEX = " + tomlStr("1"));
  }
  if (store === "file") {
    lines.push("SYSD_LOG_FILE_DIR = " + tomlStr("logs"));
  }
  // 单文件大小与日志总大小设到很大, 使日志数据文件在测试期间足够大, 不受
  // 换文件 (100MB 默认) 与总大小清理 (2GB 默认) 影响.
  lines.push("SYSD_LOG_FILE_BYTE = " + tomlStr(String(LOG_FILE_BYTE)));
  lines.push("SYSD_LOG_TOTAL_BYTE = " + tomlStr(String(LOG_TOTAL_BYTE)));
  // 启用单 unit 日志限速, 全局设为一个足够大的上限: 1 秒窗口 1000 万条.
  // 全速场景中单个 unit 的速率远低于此值, 测试全程不会实际触发限速,
  // 只是让限速逻辑保持开启, 与默认关闭/低限速区分开.
  lines.push("SYSD_LOG_RATE_LIMIT_INTERVAL_S = " + tomlStr("1"));
  lines.push("SYSD_LOG_RATE_LIMIT_BURST_N = " + tomlStr("10000000"));
  lines.push("");

  for (let i = 0; i < scenario.services; i++) {
    const name = `stress-${i}.service`;
    const label = `${scenario.name}-${i}`;
    const exec = execArgv(scenario, i, dir).join(" ");
    lines.push("[[t.sysd]]");
    lines.push(tomlStr("env:Unit") + " = " + tomlStr(name));
    lines.push(
      tomlStr("env:Unit.Description") + " = " + tomlStr(`log stress ${label}`),
    );
    lines.push(tomlStr("env:Service.Type") + " = " + tomlStr("simple"));
    lines.push(tomlStr("env:Service.ExecStart") + " = " + tomlStr(exec));
    lines.push(
      tomlStr("env:Install.WantedBy") + " = " + tomlStr("default.target"),
    );
    lines.push("");
  }

  const confPath = path.join(dir, "log-stress.conf.toml");
  fs.writeFileSync(confPath, lines.join("\n"));
  // dbPath 指向日志数据库 (log 表所在文件), 供 readDbStats 读取.
  // logDir 指向日志文件目录 (日志文件模式), 供 readFileStats 读取.
  return {
    confPath,
    dbPath: path.join(dir, "stress.log.db"),
    logDir: store === "file" ? path.join(dir, "logs") : null,
  };
}

// 等待 init 就绪: 反复用 whoami 连接, 直到成功或超时.
async function waitReady(ctl, machine, dir, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const r = await run(ctl, ["--machine=" + machine, "whoami", "--json"], {
      cwd: dir,
    });
    if (r.code === 0) {
      return true;
    }
    await sleep(50);
  }
  return false;
}

// 读取一个 service 的 marker 文件.
function readMarker(dir, i) {
  const p = path.join(dir, `done-${i}`);
  if (!fs.existsSync(p)) {
    return null;
  }
  const text = fs.readFileSync(p, "utf8").trim();
  const parts = text.split("\n").map((s) => Number(s.trim()));
  return {
    outCount: Number.isFinite(parts[0]) ? parts[0] : 0,
    errCount: Number.isFinite(parts[1]) ? parts[1] : 0,
    outBytes: Number.isFinite(parts[2]) ? parts[2] : 0,
    errBytes: Number.isFinite(parts[3]) ? parts[3] : 0,
  };
}

// 汇总场景内所有 service 的产出, 返回 { lines, bytes, missing }.
function readProduced(scenario, dir) {
  let lines = 0;
  let bytes = 0;
  let missing = false;
  for (let i = 0; i < scenario.services; i++) {
    const m = readMarker(dir, i);
    if (!m) {
      missing = true;
      continue;
    }
    lines += m.outCount + m.errCount;
    bytes += m.outBytes + m.errBytes;
  }
  return { lines, bytes, missing };
}

// 用 node:sqlite 读取数据库统计. bytes 为 true 时额外统计 msg 总长度.
// 测试数据为 ASCII (pad 为 `x`), 因此 SQLite `LENGTH(msg)` 字符数等于字节数.
// 打开失败时重试几次, 避免 init 退出后仍有短暂占用.
async function readDbStats(dbPath, opts = {}) {
  let lastErr = null;
  for (let i = 0; i < 5; i++) {
    let db = null;
    try {
      db = new DatabaseSync(dbPath, { readOnly: true });
      const countRow = db
        .prepare(
          "SELECT COUNT(*) AS n FROM log WHERE level IN ('stdout','stderr')",
        )
        .get();
      const totalRow = db.prepare("SELECT COUNT(*) AS n FROM log").get();
      let bytesRow = null;
      if (opts.bytes) {
        bytesRow = db
          .prepare(
            "SELECT COALESCE(SUM(LENGTH(msg)), 0) AS b FROM log WHERE level IN ('stdout','stderr')",
          )
          .get();
      }
      db.close();
      return {
        stored: Number(countRow.n),
        totalRows: Number(totalRow.n),
        storedBytes: bytesRow ? Number(bytesRow.b) : null,
      };
    } catch (e) {
      lastErr = e;
      if (db) {
        try {
          db.close();
        } catch (_) {
          // 忽略关闭失败, 继续重试.
        }
      }
      await sleep(200);
    }
  }
  return {
    stored: null,
    totalRows: null,
    storedBytes: null,
    error: lastErr ? String(lastErr) : "read db failed",
  };
}

// 流式读取一个 JSONL 日志文件: 跳过首行版本标记, 逐行解析后回调 onRow.
// 使用 readline 逐行处理, 避免一次把大文件全部读入内存 (Node 单字符串上限约
// 512MB, 超过后 readFileSync 会报错).
function countLogFile(filePath, onRow) {
  return new Promise((resolve, reject) => {
    const input = fs.createReadStream(filePath, { encoding: "utf8" });
    const rl = readline.createInterface({ input, crlfDelay: Infinity });
    let first = true;
    rl.on("line", (line) => {
      if (first) {
        first = false;
        return;
      }
      if (line === "") {
        return;
      }
      let m = null;
      try {
        m = JSON.parse(line);
      } catch (_) {
        // 损坏的行跳过, 不影响整体统计.
        return;
      }
      if (typeof m.level !== "string") {
        return;
      }
      onRow(m);
    });
    rl.on("close", resolve);
    rl.on("error", reject);
  });
}

// 读取日志文件模式的统计. 扫描日志目录中的 `ULID.log` 文件, 跳过每文件第 1 行
// 版本标记, 统计 level 为 stdout/stderr 的日志条数与 msg 总字节.
// 语义与 readDbStats 一致, 便于对比两种存储模式.
// bytes 为 true 时额外统计 msg 总长度. 测试数据为 ASCII (pad 为 `x`),
// 因此 msg 的字符数等于字节数.
async function readFileStats(logDir, opts = {}) {
  let lastErr = null;
  for (let i = 0; i < 5; i++) {
    try {
      let stored = 0;
      let totalRows = 0;
      let storedBytes = 0;
      const names = fs.readdirSync(logDir).filter((n) => n.endsWith(".log"));
      for (const name of names) {
        await countLogFile(path.join(logDir, name), (m) => {
          totalRows++;
          if (m.level === "stdout" || m.level === "stderr") {
            stored++;
            if (opts.bytes) {
              storedBytes += Buffer.byteLength(String(m.msg ?? ""));
            }
          }
        });
      }
      return {
        stored,
        totalRows,
        storedBytes: opts.bytes ? storedBytes : null,
      };
    } catch (e) {
      lastErr = e;
      await sleep(200);
    }
  }
  return {
    stored: null,
    totalRows: null,
    storedBytes: null,
    error: lastErr ? String(lastErr) : "read log files failed",
  };
}

// 从 init stderr 中解析 debug 空日志写入线程 (`SYSD_DEBUG_LOG_NULL=1`) 输出的
// 单行统计 JSON. 返回结构与 readDbStats / readFileStats 一致, 并额外返回
// receivedBytes (接收日志内容总字节). stored = stdout + stderr 条数,
// storedBytes = stdout + stderr 的 msg 字节, totalRows = 接收总条数.
function readNullStats(stderr) {
  const missing = (msg) => ({
    stored: null,
    totalRows: null,
    storedBytes: null,
    receivedBytes: null,
    error: msg,
  });

  const marker = '"log-debug-null"';
  const last = stderr.lastIndexOf(marker);
  if (last < 0) {
    return missing("log-debug-null stats not found");
  }

  const lineStart = stderr.lastIndexOf("\n", last) + 1;
  const brace = stderr.indexOf("{", lineStart);
  if (brace < 0) {
    return missing("log-debug-null stats JSON brace not found");
  }

  const lineEnd = stderr.indexOf("\n", brace);
  const line = lineEnd < 0 ? stderr.slice(brace) : stderr.slice(brace, lineEnd);

  let obj = null;
  try {
    obj = JSON.parse(line);
  } catch (e) {
    return missing(String(e));
  }

  const countBy = obj.count_by_level || {};
  const byteBy = obj.byte_by_level || {};
  return {
    stored: (Number(countBy.stdout) || 0) + (Number(countBy.stderr) || 0),
    totalRows: Number(obj.count) || 0,
    storedBytes: (Number(byteBy.stdout) || 0) + (Number(byteBy.stderr) || 0),
    receivedBytes: Number(obj.byte) || 0,
  };
}

// 读取指定进程的内存占用 (RSS, 单位字节). 不支持时返回 null.
function readRss(pid) {
  if (process.platform === "linux") {
    const p = `/proc/${pid}/status`;
    if (!fs.existsSync(p)) {
      return null;
    }
    const text = fs.readFileSync(p, "utf8");
    const m = text.match(/^VmRSS:\s+(\d+)\s+kB$/m);
    return m ? Number(m[1]) * 1024 : null;
  }
  if (process.platform === "win32") {
    try {
      const out = childProcess.execFileSync(
        "powershell",
        [
          "-NoProfile",
          "-NonInteractive",
          "-Command",
          `(Get-Process -Id ${pid} -ErrorAction SilentlyContinue).WorkingSet64`,
        ],
        {
          encoding: "utf8",
          windowsHide: true,
          stdio: ["ignore", "pipe", "pipe"],
        },
      );
      const text = String(out).trim();
      // 进程已退出时 stdout 为空, 应视为无数据 (而不是 0).
      if (text === "") {
        return null;
      }
      const n = Number(text);
      return Number.isFinite(n) ? n : null;
    } catch (_) {
      return null;
    }
  }
  return null;
}

// 用 `whoami --json` 读取 init 自身 pid. 连接或解析失败时重试, 直到超时.
// Windows 的 soft-reboot 会更换 init 进程 pid, 用此函数找到新 pid.
async function readInitPid(ctl, machine, dir, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const r = await run(ctl, ["--machine=" + machine, "whoami", "--json"], {
      cwd: dir,
    });
    if (r.code === 0) {
      try {
        const obj = JSON.parse(r.stdout.trim());
        if (obj && Number.isFinite(obj.Pid)) {
          return obj.Pid;
        }
      } catch (_) {
        // 输出解析失败, 重试.
      }
    }
    await sleep(50);
  }
  return null;
}

// 启动内存采样, 返回 { stop }.
// getPid 为函数时每次采样调用它获取当前 pid (Windows soft-reboot 会换 pid),
// 为数字时固定使用此 pid.
// stop() 返回 { min, max, avg, count, samples } (均为字节或样本).
function startRssSampler(getPid, intervalMs) {
  let min = null;
  let max = null;
  let sum = 0;
  let count = 0;
  const samples = [];
  const timer = setInterval(() => {
    const pid = typeof getPid === "function" ? getPid() : getPid;
    if (pid === null || pid === undefined) {
      return;
    }
    const v = readRss(pid);
    if (v === null) {
      return;
    }
    samples.push(v);
    sum += v;
    count++;
    if (min === null || v < min) {
      min = v;
    }
    if (max === null || v > max) {
      max = v;
    }
  }, intervalMs);
  return {
    stop() {
      clearInterval(timer);
      return {
        min,
        max,
        avg: count > 0 ? sum / count : null,
        count,
        samples,
      };
    },
  };
}

// 统计 init stderr 中丢弃警告出现的次数 (限速警告, 只反映是否发生丢弃).
function countDrops(stderr) {
  const re = /dropping log/g;
  const m = stderr.match(re);
  return m ? m.length : 0;
}

function fmt(n) {
  if (n === null || n === undefined) {
    return "-";
  }
  if (typeof n === "number") {
    return Math.round(n).toLocaleString("en-US");
  }
  return String(n);
}

function fmtBytes(n) {
  if (n === null || n === undefined) {
    return "-";
  }
  const units = ["B", "KB", "MB", "GB"];
  let v = n;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v.toFixed(1)}${units[i]}`;
}

// 格式化吞吐, 同时输出 条/s 与字节/s (MB/s 等).
function fmtThroughput(linesPerSec, bytesPerSec) {
  const lines = linesPerSec === null || linesPerSec === undefined
    ? "-"
    : `${fmt(linesPerSec)} 条/s`;
  const bytes = bytesPerSec === null || bytesPerSec === undefined
    ? "-"
    : `${fmtBytes(bytesPerSec)}/s`;
  return `${lines} (${bytes})`;
}

module.exports = {
  REPO_ROOT,
  EMIT_JS,
  DRAIN_MS,
  DEFAULT_SAMPLE_MS,
  sleep,
  run,
  waitForText,
  spawnLong,
  findBinary,
  toPosix,
  tomlStr,
  buildEnv,
  buildConfig,
  waitReady,
  readMarker,
  readProduced,
  readDbStats,
  readFileStats,
  readNullStats,
  readRss,
  readInitPid,
  startRssSampler,
  countDrops,
  fmt,
  fmtBytes,
  fmtThroughput,
};
