# NixOS VM test for the privileged network accounting helper:
#   nix build .#checks.x86_64-linux.netmon-vm
# Covers D-Bus activation by an unprivileged user, the reduced privileges of
# the service, per-process TCP byte accounting, entry removal on process exit,
# and exit after the idle timeout.
{
  pkgs,
  self,
}: let
  payload = 8 * 1024 * 1024;

  # Prints its pid, sends `payload` bytes over loopback TCP, then stays alive so
  # its counters remain in the map.
  client = pkgs.writeText "netmon-client.py" ''
    import os, socket, time
    print(os.getpid(), flush=True)
    s = socket.create_connection(("127.0.0.1", 9000))
    s.sendall(b"x" * ${toString payload})
    time.sleep(3600)
  '';

  # Prints its pid, then drains every connection until EOF. Looping matters:
  # the test driver's port probe is a connection too.
  server = pkgs.writeText "netmon-server.py" ''
    import os, socket
    srv = socket.create_server(("127.0.0.1", 9000))
    print(os.getpid(), flush=True)
    while True:
        conn, _ = srv.accept()
        while conn.recv(65536):
            pass
        conn.close()
  '';
in
  pkgs.testers.runNixOSTest {
    name = "subniri-netmon";

    nodes.machine = {
      imports = [self.nixosModules.subniri];
      services.subniri.netmon.enable = true;
      users.users.alice.isNormalUser = true;
      environment.systemPackages = [pkgs.python3];
    };

    testScript = ''
      import json

      def snapshot():
          out = machine.succeed(
              "su alice -c 'busctl --system --json=short call "
              "de.icytv.subniri.NetMon /de/icytv/subniri/NetMon "
              "de.icytv.subniri.NetMon Snapshot'"
          )
          return {int(pid): tuple(v) for pid, v in json.loads(out)["data"][0].items()}

      machine.wait_for_unit("multi-user.target")

      with subtest("activated on demand by an unprivileged user"):
          machine.fail("systemctl is-active subniri-netmon.service")
          avail = machine.succeed(
              "su alice -c 'busctl --system get-property de.icytv.subniri.NetMon "
              "/de/icytv/subniri/NetMon de.icytv.subniri.NetMon Available'"
          )
          assert avail.strip() == "b true", avail
          machine.succeed("systemctl is-active subniri-netmon.service")

      with subtest("runs unprivileged with only CAP_BPF and CAP_PERFMON"):
          pid = machine.succeed("systemctl show -p MainPID --value subniri-netmon").strip()
          assert machine.succeed(f"stat -c %U /proc/{pid}").strip() == "subniri-netmon"
          caps = machine.succeed(f"grep CapEff /proc/{pid}/status").split()[1]
          # CAP_PERFMON = 38, CAP_BPF = 39
          assert int(caps, 16) == (1 << 38) | (1 << 39), caps

      with subtest("counts per-process TCP bytes"):
          machine.succeed("su alice -c 'python3 ${server} > /tmp/server.pid &'")
          machine.wait_for_open_port(9000)
          # Probes only count from attach time; make sure the helper (and its
          # idle timer) is fresh before generating traffic.
          snapshot()
          machine.succeed("su alice -c 'python3 ${client} > /tmp/client.pid &'")
          machine.wait_until_succeeds("test -s /tmp/client.pid")
          server_pid = int(machine.succeed("cat /tmp/server.pid"))
          client_pid = int(machine.succeed("cat /tmp/client.pid"))

          def counted(_):
              snap = snapshot()
              return (
                  snap.get(client_pid, (0, 0))[0] >= ${toString payload}
                  and snap.get(server_pid, (0, 0))[1] >= ${toString payload}
              )

          retry(counted, timeout_seconds=30)
          snap = snapshot()
          print(f"client {snap[client_pid]}, server {snap[server_pid]}")

      with subtest("entries are removed when the process exits"):
          machine.succeed(f"kill {client_pid}")
          retry(lambda _: client_pid not in snapshot(), timeout_seconds=30)

      with subtest("exits after the idle timeout"):
          machine.wait_until_fails("systemctl is-active subniri-netmon.service", timeout=90)
    '';
  }
