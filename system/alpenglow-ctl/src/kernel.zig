const builtin = @import("builtin");
const std = @import("std");
const linux = std.os.linux;
const mem = std.mem;
const common = @import("common");

const MyArrayList = common.MyArrayList;
const SyscallError = common.SyscallError;
const getErrno = common.getErrno;
const checkSyscall = common.checkSyscall;
const pathToZ = common.pathToZ;
const sysOpen = common.sysOpen;
const sysOpenat = common.sysOpenat;
const sysRead = common.sysRead;
const sysWrite = common.sysWrite;
const sysClose = common.sysClose;
const sysMkdir = common.sysMkdir;
const makeDir = common.makeDir;
const makePathRecursive = common.makePathRecursive;
const writeFile = common.writeFile;
const readFileLimited = common.readFileLimited;
const writeStderr = common.writeStderr;

const DFL_POL = "/etc/alpenglow/kernel-policy.json";
const DFL_RUN = "/run/alpenglow/runtime-state.env";

const CgPol = struct {
    path: []const u8,
    cpu_weight: ?u64 = null,
    io_weight: ?u64 = null,
    memory_high: ?[]const u8 = null,
    memory_max: ?[]const u8 = null,
    pids_max: ?u64 = null,
};

const KernelPolicy = struct {
    profile: []const u8,
    groups: []const CgPol = &.{},
    sysctl: std.json.ArrayHashMap([]const u8) = .{},
};

const InvalidCgroupPath = error{InvalidCgroupPath};

const KernelFileError = error{ PathTooLong, ValueTooLong };

fn validateCgroupPolicyPath(path: []const u8) InvalidCgroupPath!void {
    const prefix = "alpenglow/";
    if (!mem.startsWith(u8, path, prefix)) return error.InvalidCgroupPath;
    try validateCgroupAttachGroup(path[prefix.len..]);
}

fn validateCgroupAttachGroup(group: []const u8) InvalidCgroupPath!void {
    if (group.len == 0 or group.len > 255 or mem.eql(u8, group, ".") or mem.indexOf(u8, group, "..") != null) return error.InvalidCgroupPath;
    for (group) |ch| {
        switch (ch) {
            'a'...'z', '0'...'9', '.', '_', '-' => {},
            else => return error.InvalidCgroupPath,
        }
    }
}

fn readCmdline(allocator: std.mem.Allocator) ![]const []const u8 {
    var path_buf: [4096]u8 = undefined;
    const path_z = pathToZ("/proc/self/cmdline", &path_buf) orelse return error.NameTooLong;
    const fd = try sysOpen(path_z, .{ .ACCMODE = .RDONLY, .CLOEXEC = true }, 0);
    defer sysClose(fd);
    var raw = MyArrayList(u8).init(allocator);
    errdefer raw.deinit();
    while (true) {
        var chunk: [4096]u8 = undefined;
        const n = try sysRead(fd, &chunk);
        if (n == 0) break;
        try raw.appendSlice(chunk[0..n]);
    }
    const data = try raw.toOwnedSlice();
    defer allocator.free(data);
    var args = MyArrayList([]const u8).init(allocator);
    errdefer args.deinit();
    var start: usize = 0;
    for (data, 0..) |byte, idx| {
        if (byte == 0) {
            try args.append(try allocator.dupe(u8, data[start..idx]));
            start = idx + 1;
        }
    }
    if (start < data.len) {
        try args.append(try allocator.dupe(u8, data[start..data.len]));
    }
    return try args.toOwnedSlice();
}

pub fn run() !void {
    mainInner() catch |err| {
        writeStderr("alpenglow-kernelctl: ");
        writeStderr(@errorName(err));
        writeStderr("\n");
        std.process.exit(1);
    };
}

const Cmd = enum { apply, attach };
const Config = struct {
    policy: []const u8 = DFL_POL,
    runtime_state: []const u8 = DFL_RUN,
    dry: bool = false,
    cmd: Cmd = .apply,
    group: []const u8 = "",
    pid: u32 = 0,
};

fn flagValue(args: []const []const u8, i: *usize) ![]const u8 {
    i.* += 1;
    if (i.* >= args.len) return error.MissingArgument;
    const value = args[i.*];
    if (value.len == 0 or mem.startsWith(u8, value, "--")) return error.MissingArgument;
    return value;
}

fn parseArgs(args: []const []const u8) !Config {
    var cfg = Config{};
    var saw_command = false;
    var saw_apply_option = false;
    var i: usize = 1;
    while (i < args.len) : (i += 1) {
        const arg = args[i];
        // The multicall entry point dispatches without stripping its subcommand.
        if (i == 1 and mem.eql(u8, std.fs.path.basename(args[0]), "alpenglow-ctl") and (mem.eql(u8, arg, "kernel") or mem.eql(u8, arg, "kernelctl"))) continue;
        if (std.meta.stringToEnum(Cmd, arg)) |cmd| {
            if (saw_command or (cmd == .attach and saw_apply_option)) return error.InvalidArgument;
            cfg.cmd = cmd;
            saw_command = true;
        } else if (mem.eql(u8, arg, "--dry-run")) {
            cfg.dry = true;
        } else if (cfg.cmd == .apply and mem.eql(u8, arg, "--policy")) {
            saw_apply_option = true;
            cfg.policy = try flagValue(args, &i);
        } else if (cfg.cmd == .apply and mem.eql(u8, arg, "--runtime-state")) {
            saw_apply_option = true;
            cfg.runtime_state = try flagValue(args, &i);
        } else if (cfg.cmd == .attach and mem.eql(u8, arg, "--group")) {
            cfg.group = try flagValue(args, &i);
        } else if (cfg.cmd == .attach and mem.eql(u8, arg, "--pid")) {
            const value = try flagValue(args, &i);
            for (value) |ch| if (!std.ascii.isDigit(ch)) return error.InvalidPid;
            cfg.pid = std.fmt.parseInt(u32, value, 10) catch return error.InvalidPid;
            if (cfg.pid == 0 or cfg.pid > std.math.maxInt(i32)) return error.InvalidPid;
        } else {
            return error.InvalidArgument;
        }
    }
    if (cfg.cmd == .attach and (cfg.group.len == 0 or cfg.pid == 0)) return error.MissingArgument;
    return cfg;
}

fn mainInner() !void {
    const allocator = std.heap.page_allocator;
    const args = try readCmdline(allocator);

    const cfg = try parseArgs(args);

    switch (cfg.cmd) {
        .attach => {
            try validateCgroupAttachGroup(cfg.group);
            if (cfg.dry) return;
            const cg = try std.fmt.allocPrint(allocator, "/sys/fs/cgroup/alpenglow/{s}", .{cfg.group});
            defer allocator.free(cg);
            try makePathRecursive(cg);
            const buf = try std.fmt.allocPrint(allocator, "{d}\n", .{cfg.pid});
            defer allocator.free(buf);
            try writeKernelFile(cg, "cgroup.procs", buf);
        },
        .apply => {
            const raw = try readFileLimited(allocator, cfg.policy, 1024 * 1024);
            defer allocator.free(raw);
            const parsed = try std.json.parseFromSlice(KernelPolicy, allocator, raw, .{ .ignore_unknown_fields = true });
            defer parsed.deinit();
            const policy = parsed.value;
            if (policy.profile.len == 0 or mem.indexOfAny(u8, policy.profile, "\x00\r\n") != null or
                mem.indexOfAny(u8, cfg.policy, "\r\n") != null) return error.InvalidPolicy;
            for (policy.groups) |group| {
                try validateCgroupPolicyPath(group.path);
                for ([_]?[]const u8{ group.memory_high, group.memory_max }) |limit| {
                    if (limit) |value| {
                        if (value.len >= 4096) return error.ValueTooLong;
                    }
                }
            }

            const prefix = "/proc/sys/";
            var path: [256]u8 = undefined;
            const sysctls = policy.sysctl.map;
            for (sysctls.keys()) |name| {
                if (name.len > path.len - prefix.len) return error.PathTooLong;
                if (name.len == 0 or name[0] == '.' or name[name.len - 1] == '.' or
                    mem.indexOf(u8, name, "..") != null or mem.indexOfAny(u8, name, "/\x00") != null) return error.InvalidSysctl;
            }

            if (cfg.dry) return;
            // ponytail: modules loaded via kernel cmdline, skip modprobe spawn
            @memcpy(path[0..prefix.len], prefix);
            for (sysctls.keys(), sysctls.values()) |name, value| {
                for (name, prefix.len..) |ch, i| path[i] = if (ch == '.') '/' else ch;
                writeFile(path[0 .. prefix.len + name.len], value, false) catch {};
            }
            try applyCgroups(allocator, policy.groups);
            try writeEnv(cfg.runtime_state, cfg.policy, policy.profile);
        },
    }
}

test "parseArgs keeps the no-argument service invocation and multicall dispatch" {
    const testing = std.testing;
    const service = try parseArgs(&.{"alpenglow-kernelctl"});
    try testing.expectEqual(Cmd.apply, service.cmd);
    try testing.expect(!service.dry);
    try testing.expectEqualStrings(DFL_POL, service.policy);
    try testing.expectEqualStrings(DFL_RUN, service.runtime_state);

    const cfg = try parseArgs(&.{ "alpenglow-ctl", "kernelctl", "--dry-run", "attach", "--pid", "1234", "--group", "system" });
    try testing.expectEqual(Cmd.attach, cfg.cmd);
    try testing.expect(cfg.dry);
}

test "parseArgs parses apply arguments correctly" {
    const testing = std.testing;
    const args = &[_][]const u8{ "kernelctl", "--dry-run", "--policy", "/tmp/pol.json", "--runtime-state", "/tmp/run.env" };
    const cfg = try parseArgs(args);
    try testing.expectEqual(Cmd.apply, cfg.cmd);
    try testing.expectEqual(true, cfg.dry);
    try testing.expectEqualStrings("/tmp/pol.json", cfg.policy);
    try testing.expectEqualStrings("/tmp/run.env", cfg.runtime_state);
}

test "parseArgs parses attach arguments correctly" {
    const testing = std.testing;
    const args = &[_][]const u8{ "kernelctl", "attach", "--group", "system", "--pid", "1234", "--dry-run" };
    const cfg = try parseArgs(args);
    try testing.expectEqual(Cmd.attach, cfg.cmd);
    try testing.expectEqualStrings("system", cfg.group);
    try testing.expectEqual(@as(u32, 1234), cfg.pid);
    try testing.expectEqual(true, cfg.dry);
}

test "parseArgs never consumes dry-run as a flag value" {
    const testing = std.testing;
    try testing.expectError(error.MissingArgument, parseArgs(&.{ "kernelctl", "--policy", "--dry-run" }));
    try testing.expectError(error.MissingArgument, parseArgs(&.{ "kernelctl", "--runtime-state", "--dry-run" }));
    try testing.expectError(error.MissingArgument, parseArgs(&.{ "kernelctl", "attach", "--group", "--dry-run", "--pid", "1" }));
    try testing.expectError(error.MissingArgument, parseArgs(&.{ "kernelctl", "attach", "--pid", "--dry-run" }));
}

test "parseArgs rejects incomplete or invalid requests" {
    const testing = std.testing;
    try testing.expectError(error.InvalidArgument, parseArgs(&.{ "kernelctl", "--dry-ru" }));
    try testing.expectError(error.InvalidArgument, parseArgs(&.{ "kernelctl", "apply", "attach", "--group", "system", "--pid", "1" }));
    try testing.expectError(error.InvalidArgument, parseArgs(&.{ "kernelctl", "--policy", "policy.json", "attach", "--group", "system", "--pid", "1" }));
    try testing.expectError(error.MissingArgument, parseArgs(&.{ "kernelctl", "--policy", "" }));
    try testing.expectError(error.MissingArgument, parseArgs(&.{ "kernelctl", "attach", "--group", "system" }));
    try testing.expectError(error.MissingArgument, parseArgs(&.{ "kernelctl", "attach", "--pid", "1" }));
    for ([_][]const u8{ "0", "-1", "abc", "1_2", "2147483648", "4294967296" }) |pid| {
        try testing.expectError(error.InvalidPid, parseArgs(&.{ "kernelctl", "attach", "--group", "system", "--pid", pid }));
    }
}

fn applyCgroups(alloc: mem.Allocator, groups: []const CgPol) !void {
    makeDir("/sys/fs/cgroup/alpenglow/") catch {};
    for (groups) |g| {
        const dir = try std.fmt.allocPrint(alloc, "/sys/fs/cgroup/{s}", .{g.path});
        defer alloc.free(dir);
        makeDir(dir) catch {};
        try wU64(dir, "cpu.weight", g.cpu_weight);
        try wU64(dir, "io.weight", g.io_weight);
        try wStr(dir, "memory.high", g.memory_high);
        try wStr(dir, "memory.max", g.memory_max);
        try wU64(dir, "pids.max", g.pids_max);
    }
}

fn wU64(dir: []const u8, f: []const u8, v: ?u64) !void {
    if (v) |x| {
        var b: [32]u8 = undefined;
        try writeKernelFile(dir, f, try std.fmt.bufPrint(&b, "{d}\n", .{x}));
    }
}
fn wStr(dir: []const u8, f: []const u8, v: ?[]const u8) !void {
    if (v) |s| {
        try writeKernelFile(dir, f, s);
    }
}

fn writeKernelFile(dir: []const u8, file: []const u8, val: []const u8) KernelFileError!void {
    const path_len = dir.len + 1 + file.len;
    // ponytail: max path from /sys/fs/cgroup/ + group path + filename
    var b: [4096]u8 = undefined;
    if (path_len + 1 > b.len) return error.PathTooLong;
    @memcpy(b[0..dir.len], dir);
    b[dir.len] = '/';
    @memcpy(b[dir.len + 1 ..][0..file.len], file);
    const combined = b[0..path_len];
    var buf: [4096]u8 = undefined;
    if (val.len + 1 > buf.len) return error.ValueTooLong;
    @memcpy(buf[0..val.len], val);
    if (val.len == 0 or val[val.len - 1] != '\n') {
        buf[val.len] = '\n';
    }
    const data = buf[0 .. val.len + @intFromBool(val.len == 0 or val[val.len - 1] != '\n')];
    writeFile(combined, data, false) catch {};
}

fn writeEnv(path: []const u8, policy: []const u8, profile: []const u8) !void {
    if (std.fs.path.dirname(path)) |parent| try makePathRecursive(parent);
    const state = try std.fmt.allocPrint(std.heap.page_allocator, "ALPENGLOW_KERNEL_POLICY_FILE={s}\nALPENGLOW_KERNEL_POLICY_PROFILE={s}\n", .{ policy, profile });
    defer std.heap.page_allocator.free(state);
    try writeFile(path, state, true);
}

/// Zig 0.16 testing.tmpDir lives at cwd/.zig-cache/tmp/{sub_path}.
fn kernelctlTestTmpAbsPath(alloc: mem.Allocator, tmp: std.testing.TmpDir) ![]const u8 {
    var rel_z: [256]u8 = undefined;
    const rel = try std.fmt.bufPrint(&rel_z, ".zig-cache/tmp/{s}", .{tmp.sub_path[0..]});
    rel_z[rel.len] = 0;
    var out: [std.posix.PATH_MAX]u8 = undefined;
    const rp = std.c.realpath(@ptrCast(&rel_z), &out) orelse return error.RealpathFailed;
    return alloc.dupe(u8, mem.sliceTo(rp, 0));
}

fn readTmpFile(tmp: std.testing.TmpDir, name: []const u8, buf: []u8) ![]u8 {
    return tmp.dir.readFile(std.testing.io, name, buf);
}

test "runtime state retains the policy file and profile together" {
    if (builtin.os.tag != .linux) return;
    const testing = std.testing;
    var tmp = testing.tmpDir(.{});
    defer tmp.cleanup();
    const dir = try kernelctlTestTmpAbsPath(testing.allocator, tmp);
    defer testing.allocator.free(dir);
    const path = try std.fs.path.join(testing.allocator, &.{ dir, "state.env" });
    defer testing.allocator.free(path);
    try writeEnv(path, "/etc/policy.json", "desktop");
    var buf: [256]u8 = undefined;
    try testing.expectEqualStrings("ALPENGLOW_KERNEL_POLICY_FILE=/etc/policy.json\nALPENGLOW_KERNEL_POLICY_PROFILE=desktop\n", try readTmpFile(tmp, "state.env", &buf));
}

test "validateCgroupPolicyPath accepts policy paths" {
    try validateCgroupPolicyPath("alpenglow/system");
    try validateCgroupPolicyPath("alpenglow/foreground-renderer");
    try validateCgroupPolicyPath("alpenglow/gpu-compositor");
}

test "validateCgroupPolicyPath rejects unsafe paths" {
    const testing = std.testing;
    try testing.expectError(error.InvalidCgroupPath, validateCgroupPolicyPath("alpenglow/../etc"));
    try testing.expectError(error.InvalidCgroupPath, validateCgroupPolicyPath("alpenglow/system/extra"));
    try testing.expectError(error.InvalidCgroupPath, validateCgroupPolicyPath("other/system"));
    try testing.expectError(error.InvalidCgroupPath, validateCgroupPolicyPath("alpenglow/"));
    try testing.expectError(error.InvalidCgroupPath, validateCgroupPolicyPath("alpenglow/BAD"));
}

test "validateCgroupAttachGroup accepts group names" {
    try validateCgroupAttachGroup("system");
    try validateCgroupAttachGroup("foreground-renderer");
}

test "validateCgroupAttachGroup rejects unsafe groups" {
    const testing = std.testing;
    try testing.expectError(error.InvalidCgroupPath, validateCgroupAttachGroup(".."));
    try testing.expectError(error.InvalidCgroupPath, validateCgroupAttachGroup("system/extra"));
    try testing.expectError(error.InvalidCgroupPath, validateCgroupAttachGroup(""));
    try testing.expectError(error.InvalidCgroupPath, validateCgroupAttachGroup("BAD"));
}

test "wU64 writes correctly" {
    if (builtin.os.tag != .linux) return;
    const testing = std.testing;
    var tmp = testing.tmpDir(.{});
    defer tmp.cleanup();

    const tmp_path = try kernelctlTestTmpAbsPath(testing.allocator, tmp);
    defer testing.allocator.free(tmp_path);
    try wU64(tmp_path, "test.txt", 42);

    var buf: [32]u8 = undefined;
    const data = try readTmpFile(tmp, "test.txt", &buf);
    try testing.expectEqualStrings("42\n", data);
}

test "wU64 does not write on null" {
    const testing = std.testing;
    var tmp = testing.tmpDir(.{});
    defer tmp.cleanup();

    const tmp_path = try kernelctlTestTmpAbsPath(testing.allocator, tmp);
    defer testing.allocator.free(tmp_path);
    try wU64(tmp_path, "test_null.txt", null);

    tmp.dir.access(std.testing.io, "test_null.txt", .{}) catch |err| {
        try testing.expect(err == error.FileNotFound);
        return;
    };
    return error.ExpectedFileNotFound;
}

test "wU64 writes zero correctly" {
    if (builtin.os.tag != .linux) return;
    const testing = std.testing;
    var tmp = testing.tmpDir(.{});
    defer tmp.cleanup();

    const tmp_path = try kernelctlTestTmpAbsPath(testing.allocator, tmp);
    defer testing.allocator.free(tmp_path);
    try wU64(tmp_path, "test_zero.txt", 0);

    var buf: [32]u8 = undefined;
    const data = try readTmpFile(tmp, "test_zero.txt", &buf);
    try testing.expectEqualStrings("0\n", data);
}

test "wU64 writes max u64 correctly" {
    if (builtin.os.tag != .linux) return;
    const testing = std.testing;
    var tmp = testing.tmpDir(.{});
    defer tmp.cleanup();

    const tmp_path = try kernelctlTestTmpAbsPath(testing.allocator, tmp);
    defer testing.allocator.free(tmp_path);
    try wU64(tmp_path, "test_max.txt", std.math.maxInt(u64));

    var buf: [64]u8 = undefined;
    const data = try readTmpFile(tmp, "test_max.txt", &buf);
    try testing.expectEqualStrings("18446744073709551615\n", data);
}

test "writeKernelFile surfaces error on oversized value" {
    const testing = std.testing;
    var tmp = testing.tmpDir(.{});
    defer tmp.cleanup();
    const tmp_path = try kernelctlTestTmpAbsPath(testing.allocator, tmp);
    defer testing.allocator.free(tmp_path);

    // val.len + 1 must exceed the 4096-byte internal write buffer.
    var big: [4096]u8 = undefined;
    @memset(big[0..], 'x');
    try testing.expectError(error.ValueTooLong, writeKernelFile(tmp_path, "oversized.txt", big[0..]));
}
