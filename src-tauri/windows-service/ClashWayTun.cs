// Build with the inbox .NET Framework compiler. The SCM is the only IPC
// endpoint. The service accepts a process ID and two loopback ports and validated TUN options, never
// paths, user profiles, controller requests, scripts or command lines.
using System;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Net;
using System.Runtime.InteropServices;
using System.Security.AccessControl;
using System.Security.Cryptography;
using System.Security.Principal;
using System.ServiceProcess;
using System.Threading;
using Microsoft.Win32;

internal sealed class ClashWayTun : ServiceBase
{
    const string NameId = "ClashWayTun";
    const string Binary = "ClashWayTun.exe";
    const string CoreHash = "C9FD94DDD922BBF0151D046F3B3DB4F4BE02DA9F8BFC32CF288ACDE0CD507F27";
    static readonly string Root = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "Clash Way TUN");
    static readonly string Installed = Path.Combine(Root, Binary);
    static readonly string Self = typeof(ClashWayTun).Assembly.Location;
    static readonly string RegistryPath = @"HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Services\" + NameId;

    static int Main(string[] args)
    {
        try
        {
            if (args.Length == 0) {
                ServiceBase.Run(new ClashWayTun());
                return 0;
            }
            if (args.Length == 1 && (args[0] == "install" || args[0] == "remove" ||
                args[0] == "sync" || args[0] == "uninstall")) {
                // Capture the original account before an over-the-shoulder UAC prompt.
                string sid = WindowsIdentity.GetCurrent().User.Value;
                string op = args[0];
                if (op == "sync" || op == "uninstall") {
                    if (Registry.GetValue(RegistryPath, "ImagePath", null) == null) return 0;
                    string owner = Registry.GetValue(RegistryPath, "ClashWayOwner", null) as string;
                    if (owner != null && owner != sid) return 0;
                    if (op == "sync" && Current()) return 0;
                    op = op == "sync" ? "upgrade" : "remove";
                }
                if (new WindowsPrincipal(WindowsIdentity.GetCurrent()).IsInRole(WindowsBuiltInRole.Administrator))
                    return Main(new[] { op, sid });
                using (var elevated = Process.Start(new ProcessStartInfo(Self, op + " " + sid) {
                    Verb = "runas", UseShellExecute = true, WindowStyle = ProcessWindowStyle.Hidden
                })) {
                    elevated.WaitForExit();
                    return elevated.ExitCode;
                }
            }
            if (args.Length != 2 || !new WindowsPrincipal(WindowsIdentity.GetCurrent()).IsInRole(WindowsBuiltInRole.Administrator))
                return 5;
            var user = new SecurityIdentifier(args[1]);
            if (args[0] == "install") Install(user);
            else if (args[0] == "remove") Remove(user);
            else if (args[0] == "upgrade") Upgrade(user);
            else return 87;
            return 0;
        }
        catch (Win32Exception e) { Console.Error.WriteLine(e.Message); return e.NativeErrorCode; }
        catch (Exception e) { Console.Error.WriteLine(e.Message); return 1; }
    }

    static void Sc(string arguments)
    {
        using (var cmd = Process.Start(new ProcessStartInfo(Path.Combine(Environment.SystemDirectory, "sc.exe"), arguments) {
            UseShellExecute = false, CreateNoWindow = true
        })) {
            cmd.WaitForExit();
            if (cmd.ExitCode != 0) throw new Win32Exception(cmd.ExitCode);
        }
    }

    static void CheckCore(string path)
    {
        using (var stream = File.OpenRead(path))
        using (var sha = SHA256.Create()) {
            if (BitConverter.ToString(sha.ComputeHash(stream)).Replace("-", "") != CoreHash)
                throw new InvalidDataException("Unexpected Mihomo binary");
        }
    }

    static void Install(SecurityIdentifier user)
    {
        if (Registry.GetValue(RegistryPath, "ImagePath", null) != null || Directory.Exists(Root))
            throw new IOException("Service directory or registration already exists");
        // Stage in Program Files, never in a user-writable directory. An
        // existing directory is not reused, including during upgrades.
        string stage = Root + "." + Guid.NewGuid().ToString("N");
        var acl = new DirectorySecurity();
        acl.SetSecurityDescriptorSddlForm("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
        Directory.CreateDirectory(stage, acl);
        bool moved = false, registered = false;
        try {
            File.Copy(Self, Path.Combine(stage, Binary));
            File.Copy(Path.Combine(Path.GetDirectoryName(Self), "mihomo.exe"), Path.Combine(stage, "mihomo.exe"));
            CheckCore(Path.Combine(stage, "mihomo.exe"));
            File.WriteAllText(Path.Combine(stage, "owner"), user.Value);
            Directory.Move(stage, Root);
            moved = true;
            Sc("create " + NameId + " binPath= \"\\\"" + Installed + "\\\"\" start= demand DisplayName= \"Clash Way TUN\"");
            registered = true;
            Stamp(user);
            // Deny network logons. Only the installing account gets local
            // query/enumerate-dependents/start/stop rights, never change-config or DACL access.
            Sc("sdset " + NameId + " D:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;GA;;;BA)(A;;LCSWRPWP;;;" + user.Value + ")");
        } catch {
            if (registered) Sc("delete " + NameId);
            Directory.Delete(moved ? Root : stage, true);
            throw;
        }
    }

    // Version and owner are published in the protected service key so the
    // unelevated installer can skip UAC for unrelated or current installs.
    const int Protocol = 2;
    static string BuildHash()
    {
        using (var stream = File.OpenRead(Self))
        using (var sha = SHA256.Create()) return BitConverter.ToString(sha.ComputeHash(stream));
    }

    static bool Current()
    {
        return (Registry.GetValue(RegistryPath, "ClashWayBuild", null) as string) == BuildHash()
            && Object.Equals(Registry.GetValue(RegistryPath, "ClashWayProtocol", null), Protocol);
    }

    static void Stamp(SecurityIdentifier user)
    {
        Registry.SetValue(RegistryPath, "ClashWayOwner", user.Value);
        Registry.SetValue(RegistryPath, "ClashWayBuild", BuildHash());
        Registry.SetValue(RegistryPath, "ClashWayProtocol", Protocol);
    }

    static void CheckInstallation(SecurityIdentifier user)
    {
        if (!String.Equals(Registry.GetValue(RegistryPath, "ImagePath", null) as string,
                           "\"" + Installed + "\"", StringComparison.OrdinalIgnoreCase) ||
            (File.GetAttributes(Root) & FileAttributes.ReparsePoint) != 0 ||
            File.ReadAllText(Path.Combine(Root, "owner")) != user.Value)
            throw new IOException("Refusing to change an unknown installation or another account's service");
        using (var service = new ServiceController(NameId)) {
            service.WaitForStatus(ServiceControllerStatus.Stopped, TimeSpan.FromSeconds(12));
        }
    }

    static void Upgrade(SecurityIdentifier user)
    {
        CheckInstallation(user);
        if (Current()) return;
        string stage = Root + "." + Guid.NewGuid().ToString("N");
        string backup = stage + ".old";
        var acl = new DirectorySecurity();
        acl.SetSecurityDescriptorSddlForm("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
        Directory.CreateDirectory(stage, acl);
        try {
            File.Copy(Self, Path.Combine(stage, Binary));
            File.Copy(Path.Combine(Path.GetDirectoryName(Self), "mihomo.exe"), Path.Combine(stage, "mihomo.exe"));
            CheckCore(Path.Combine(stage, "mihomo.exe"));
            File.WriteAllText(Path.Combine(stage, "owner"), user.Value);
            // Keep the SCM registration and its original DACL. Do not run
            // either image from a user-writable directory.
            Directory.Move(Root, backup);
            try {
                Directory.Move(stage, Root);
                Stamp(user);
            } catch {
                if (Directory.Exists(Root)) Directory.Move(Root, stage);
                Directory.Move(backup, Root);
                Registry.SetValue(RegistryPath, "ClashWayProtocol", 0);
                throw;
            }
            Directory.Delete(backup, true);
        } finally {
            if (Directory.Exists(stage)) Directory.Delete(stage, true);
        }
    }

    static void Remove(SecurityIdentifier user)
    {
        CheckInstallation(user);
        Sc("delete " + NameId);
        for (int i = 0; ; i++) {
            try { Directory.Delete(Root, true); return; }
            catch (IOException) { if (i >= 30) throw; Thread.Sleep(100); }
            catch (UnauthorizedAccessException) { if (i >= 30) throw; Thread.Sleep(100); }
        }
    }

    // Validate the actual owner of both listening sockets before redirecting
    // host traffic. TCP_TABLE_OWNER_PID_LISTENER includes the owning PID.
    [DllImport("iphlpapi.dll")]
    static extern uint GetExtendedTcpTable(byte[] table, ref int size, bool sort, int family, int kind, int reserved);

    [DllImport("iphlpapi.dll")]
    static extern uint GetExtendedUdpTable(byte[] table, ref int size, bool sort, int family, int kind, int reserved);

    static bool Owns(int pid, ushort socks, ushort dns)
    {
        int size = 0;
        GetExtendedTcpTable(null, ref size, false, 2, 3, 0);
        var table = new byte[size];
        if (size < 4 || GetExtendedTcpTable(table, ref size, false, 2, 3, 0) != 0) return false;
        bool found = false;
        for (int i = 4; i + 24 <= size && (i - 4) / 24 < BitConverter.ToInt32(table, 0); i += 24) {
            int addr = BitConverter.ToInt32(table, i + 4);
            if (BitConverter.ToInt32(table, i + 20) != pid || (addr != 0 && addr != 0x0100007f)) continue;
            int port = table[i + 8] * 256 + table[i + 9];
            found |= port == socks;
        }
        if (!found) return false;
        // This version of Mihomo's DNS listener uses UDP, not TCP.
        size = 0;
        GetExtendedUdpTable(null, ref size, false, 2, 1, 0);
        table = new byte[size];
        if (size < 4 || GetExtendedUdpTable(table, ref size, false, 2, 1, 0) != 0) return false;
        for (int i = 4; i + 12 <= size && (i - 4) / 12 < BitConverter.ToInt32(table, 0); i += 12) {
            if (BitConverter.ToInt32(table, i + 8) == pid && BitConverter.ToInt32(table, i) == 0x0100007f &&
                table[i + 4] * 256 + table[i + 5] == dns) return true;
        }
        return false;
    }

    [DllImport("advapi32.dll", SetLastError = true)]
    static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr handle);

    static void VerifyOwner(Process process)
    {
        IntPtr token;
        if (!OpenProcessToken(process.Handle, 8, out token)) throw new Win32Exception();
        try {
            using (var identity = new WindowsIdentity(token)) {
                if (identity.User.Value != File.ReadAllText(Path.Combine(Root, "owner")))
                    throw new UnauthorizedAccessException("Foreign core owner");
            }
        } finally { CloseHandle(token); }
        CheckCore(process.MainModule.FileName);
    }

    // The service process and its only child share a kill-on-close job. Join
    // before launching the bridge so even a service crash cannot orphan it.
    [DllImport("kernel32.dll", SetLastError = true)] static extern IntPtr CreateJobObject(IntPtr security, string name);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool SetInformationJobObject(IntPtr job, int kind, byte[] info, int size);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);
    static void GuardLifetime()
    {
        var job = CreateJobObject(IntPtr.Zero, null);
        // JOBOBJECT_EXTENDED_LIMIT_INFORMATION (x64), LimitFlags at byte 16.
        var limits = new byte[144];
        BitConverter.GetBytes(0x2000).CopyTo(limits, 16);
        if (job == IntPtr.Zero || !SetInformationJobObject(job, 9, limits, limits.Length) ||
            !AssignProcessToJobObject(job, Process.GetCurrentProcess().Handle))
            throw new Win32Exception();
        // Intentionally held by the OS until this service process exits.
    }

    // Only the service and the verified bridge share this private session-0
    // console. SIGINT lets Mihomo close Wintun before the process exits.
    delegate bool ConsoleHandler(uint signal);
    static readonly ConsoleHandler HandleSignal = delegate(uint signal) { return signal == 0; };
    [DllImport("kernel32.dll")] static extern bool FreeConsole();
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool AllocConsole();
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool SetConsoleCtrlHandler(ConsoleHandler handler, bool add);
    [DllImport("kernel32.dll")] static extern bool GenerateConsoleCtrlEvent(uint signal, uint processGroup);

    Process owner, bridge;
    int closing;
    ClashWayTun() { ServiceName = NameId; CanShutdown = true; AutoLog = false; }

    protected override void OnStart(string[] args)
    {
        try { StartBridge(args); }
        catch (Exception error) {
            File.WriteAllText(Path.Combine(Root, "startup-error.txt"), error.GetType().Name + ": " + error.Message + Environment.NewLine + error.StackTrace);
            throw;
        }
    }

    void StartBridge(string[] args)
    {
        bool scoped = args.Length >= 4 && args[3] == "scoped";
        if (args.Length != 3 && !(args.Length == 4 && scoped) &&
            !(args.Length == 9 && (scoped || args[3] == "full")))
            throw new ArgumentException("Invalid bridge arguments");
        string settings = Options(args);
        ushort socks = UInt16.Parse(args[1]), dns = UInt16.Parse(args[2]);
        owner = Process.GetProcessById(Int32.Parse(args[0]));
        VerifyOwner(owner);
        // The REST controller may respond before both listeners are bound.
        for (int i = 0; i < 20 && !owner.HasExited && !Owns(owner.Id, socks, dns); i++)
            Thread.Sleep(75);
        if (socks == 0 || dns == 0 || dns == socks || owner.HasExited || !Owns(owner.Id, socks, dns))
            throw new InvalidOperationException("Missing user listeners");
        string exe = Path.Combine(Root, "mihomo.exe");
        CheckCore(exe);
        string config = Path.Combine(Root, "bridge.yaml");
        File.WriteAllText(config, Config(socks, dns, scoped, settings));
        GuardLifetime();
        FreeConsole();
        if (!AllocConsole() || !SetConsoleCtrlHandler(HandleSignal, true)) throw new Win32Exception();
        var start = new ProcessStartInfo(exe, "-d . -f bridge.yaml") {
            WorkingDirectory = Root, UseShellExecute = false
        };
        bridge = Process.Start(start);
        ThreadPool.QueueUserWorkItem(delegate {
            while (Interlocked.CompareExchange(ref closing, 0, 0) == 0) {
                if (owner.HasExited || bridge.HasExited) { Stop(); return; }
                Thread.Sleep(150);
            }
        });
    }

    protected override void OnShutdown() { OnStop(); }
    protected override void OnStop()
    {
        if (Interlocked.Exchange(ref closing, 1) != 0) return;
        if (bridge == null || bridge.HasExited) return;
        if (GenerateConsoleCtrlEvent(0, 0) && bridge.WaitForExit(3000)) return;
        try { bridge.Kill(); }
        catch (InvalidOperationException) { }
        bridge.WaitForExit(2000);
    }

    static string Options(string[] args)
    {
        // Never interpolate arbitrary client text into the privileged YAML.
        bool custom = args.Length == 9;
        string stack = custom ? args[4] : "mixed";
        int mtu = custom ? Int32.Parse(args[5]) : 1500;
        if ((stack != "mixed" && stack != "system" && stack != "gvisor") || mtu < 1280 || mtu > 9000)
            throw new ArgumentException("Invalid TUN stack or MTU");
        bool strict = custom && Boolean.Parse(args[6]);
        bool hijack = !custom || Boolean.Parse(args[7]);
        var routes = new System.Collections.Generic.List<string>();
        if (custom && args[8] != "-") {
            foreach (string item in args[8].Split(',')) {
                var parts = item.Split('/');
                IPAddress ip;
                int prefix;
                if (routes.Count >= 32 || parts.Length != 2 || parts[0].Contains("%") ||
                    !IPAddress.TryParse(parts[0], out ip) || !Int32.TryParse(parts[1], out prefix) ||
                    prefix < 1 || prefix > ip.GetAddressBytes().Length * 8)
                    throw new ArgumentException("Invalid route exclusion");
                routes.Add("'" + ip.ToString() + "/" + prefix + "'");
            }
        }
        return "  stack: " + stack + "\n  mtu: " + mtu + "\n  strict-route: " + (strict ? "true" : "false") +
            "\n  dns-hijack: " + (hijack ? "['any:53']" : "[]") +
            "\n  route-exclude-address: [" + String.Join(",", routes) + "]\n";
    }

    static string Config(ushort socks, ushort dns, bool scoped, string settings)
    {
        return @"mode: rule
log-level: silent
mixed-port: 0
ipv6: " + (scoped ? "false" : "true") + @"
tun:
  enable: true
  device: ClashWay
  auto-route: true
  auto-detect-interface: true
" + settings + (scoped ? "  route-address: [203.0.113.254/32]\n  inet6-address: []\n" : "") + @"dns:
  enable: true
  enhanced-mode: fake-ip
  fake-ip-range: 198.18.0.1/16
  nameserver: ['127.0.0.1:" + dns + @"']
proxies:
  - {name: UserCore, type: socks5, server: 127.0.0.1, port: " + socks + @", udp: true}
rules:
  - MATCH,UserCore
";
    }
}
