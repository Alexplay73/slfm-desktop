// slfm-bridge — LibreMetaverse tabanli envanter RPC koprusu (JSON-lines, stdin/stdout).
// Kullanim:  slfm-bridge --creds <creds.json>            (RPC: her satir bir istek)
//            slfm-bridge --creds <creds.json> --op list --folder root   (tek atim)
// stdout YALNIZ JSON; log/tanilama stderr'e gider.
using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;
using LibreMetaverse;
using Microsoft.Extensions.Logging;

namespace Slfm
{
    internal sealed class ErrLogger : ILogger
    {
        public IDisposable? BeginScope<TState>(TState state) where TState : notnull => null;
        public bool IsEnabled(LogLevel level) => level >= (Enum.TryParse<LogLevel>(Environment.GetEnvironmentVariable("SLFM_LOGLEVEL") ?? "Warning", true, out var lv) ? lv : LogLevel.Warning);
        public void Log<TState>(LogLevel level, EventId id, TState state, Exception? ex, Func<TState, Exception?, string> fmt)
        {
            if (IsEnabled(level)) Console.Error.WriteLine("[vm] " + level + " " + fmt(state, ex));
        }
    }

    internal sealed class ErrLoggerFactory : ILoggerFactory
    {
        public void AddProvider(ILoggerProvider provider) { }
        public ILogger CreateLogger(string categoryName) => new ErrLogger();
        public void Dispose() { }
    }

    internal static class Program
    {
        static GridClient? client;
        static UUID agentId = UUID.Zero;
        static string agentName = "";
        static string rootFolderId = "";
        static string loginUri = "";
        static readonly Dictionary<string, InventoryBase> Known = new();
        static readonly JsonSerializerOptions JSO = new() { WriteIndented = false };

        static void Emit(object o)
        {
            Console.Out.WriteLine(JsonSerializer.Serialize(o, JSO));
            Console.Out.Flush();
        }

        static void Log(string s) => Console.Error.WriteLine("[slfm] " + s);

        static string PermString(Permissions p)
        {
            uint m = (uint)p.BaseMask;
            return new string(new[] {
                (m & 0x40000) != 0 ? 'C' : '-',
                (m & 0x80000) != 0 ? 'M' : '-',
                (m & 0x20000) != 0 ? 'T' : '-',
            });
        }

        static Dictionary<string, object?> Entry(InventoryBase b)
        {
            var d = new Dictionary<string, object?>
            {
                ["id"] = b.UUID.ToString(),
                ["parent"] = b.ParentUUID.ToString(),
                ["name"] = b.Name ?? "",
                ["kind"] = b is InventoryFolder ? "folder" : "item",
            };
            if (b is InventoryFolder f)
            {
                d["ftype"] = f.PreferredType.ToString();
                d["desc_count"] = f.DescendentCount;
            }
            if (b is InventoryItem it)
            {
                d["type"] = it.AssetType.ToString();
                d["inv_type"] = it.InventoryType.ToString();
                d["perms"] = PermString(it.Permissions);
                d["creator"] = it.CreatorID.ToString();
                d["asset"] = it.AssetUUID.ToString();
                d["desc"] = it.Description ?? "";
                d["sale_type"] = it.SaleType.ToString();
                d["sale_price"] = it.SalePrice;
                d["flags"] = it.Flags;
                try { d["created"] = it.CreationDate.ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ"); } catch { }
            }
            return d;
        }

        static async Task<(bool ok, string? err)> WaitFolder(UUID folderId, int ms)
        {
            var tcs = new TaskCompletionSource<bool>();
            void H(object? s, FolderUpdatedEventArgs e) { if (e.FolderID == folderId) tcs.TrySetResult(e.Success); }
            client!.Inventory.FolderUpdated += H;
            try
            {
                var done = await Task.WhenAny(tcs.Task, Task.Delay(ms));
                return done == tcs.Task ? (await tcs.Task, null) : (false, "timeout waiting folder " + folderId.ToString());
            }
            finally { client.Inventory.FolderUpdated -= H; }
        }

        static InventoryBase? Find(string id)
        {
            if (!UUID.TryParse(id, out var u)) return null;
            if (client!.Inventory.Store.TryGetValue(u, out InventoryBase? b)) { Known[id] = b; return b; }
            if (Known.TryGetValue(id, out var k)) return k;
            return null;
        }

        static async Task<bool> FolderHas(UUID parentId, UUID childId)
        {
            var parent = Find(parentId.ToString());
            if (parent == null) return false;
            try
            {
                var list = await client!.Inventory.RequestFolderContentsAsync(
                    parent.UUID, agentId, true, true, InventorySortOrder.FoldersByName, CancellationToken.None);
                return list.Any(x => x.UUID == childId);
            }
            catch { return false; }
        }

        static void SendRawRemove(UUID itemId, UUID folderId)
        {
            var rem = new LibreMetaverse.Packets.RemoveInventoryObjectsPacket();
            rem.AgentData = new LibreMetaverse.Packets.RemoveInventoryObjectsPacket.AgentDataBlock { AgentID = agentId, SessionID = client!.Self.SessionID };
            rem.ItemData = itemId == UUID.Zero
                ? Array.Empty<LibreMetaverse.Packets.RemoveInventoryObjectsPacket.ItemDataBlock>()
                : new[] { new LibreMetaverse.Packets.RemoveInventoryObjectsPacket.ItemDataBlock { ItemID = itemId } };
            rem.FolderData = folderId == UUID.Zero
                ? Array.Empty<LibreMetaverse.Packets.RemoveInventoryObjectsPacket.FolderDataBlock>()
                : new[] { new LibreMetaverse.Packets.RemoveInventoryObjectsPacket.FolderDataBlock { FolderID = folderId } };
            client!.Network.SendPacket(rem);
            Log("raw remove packet sent: item=" + itemId + " folder=" + folderId);
        }

        static async Task<Dictionary<string, object?>> ListFolder(InventoryBase folder)
        {
            var items = await client!.Inventory.RequestFolderContentsAsync(
                folder.UUID, agentId, true, true, InventorySortOrder.FoldersByName, CancellationToken.None);
            var entries = items.Select(Entry).ToList();
            foreach (var ib in items) Known[ib.UUID.ToString()] = ib;
            return new Dictionary<string, object?>
            {
                ["ok"] = true,
                ["folder"] = new Dictionary<string, object?> { ["id"] = folder.UUID.ToString(), ["name"] = folder.Name, ["parent"] = folder.ParentUUID.ToString() },
                ["count"] = entries.Count,
                ["entries"] = entries,
            };
        }

        static async Task<Dictionary<string, object?>> Handle(Dictionary<string, JsonElement> req)
        {
            string op = req.TryGetValue("op", out var oe) ? (oe.GetString() ?? "") : "";
            string S(string k) => req.TryGetValue(k, out var v) && v.ValueKind == JsonValueKind.String ? v.GetString()! : "";
            List<string> Ids(string k) => req.TryGetValue(k, out var v) && v.ValueKind == JsonValueKind.Array
                ? v.EnumerateArray().Select(x => x.GetString() ?? "").Where(x => x.Length > 0).ToList() : new List<string>();

            try
            {
                switch (op)
                {
                    case "sleep":
                    {
                        int ms = req.TryGetValue("ms", out var mv) && mv.ValueKind == JsonValueKind.Number ? mv.GetInt32() : 1000;
                        await Task.Delay(ms);
                        return new() { ["ok"] = true, ["slept"] = ms };
                    }

                    case "caps":
                    {
                        var outList = new List<Dictionary<string, object?>>();
                        var sims = new List<Dictionary<string, object?>>();
                        foreach (var sim in client!.Network.Simulators)
                        {
                            var caps = sim.Caps;
                            int n = 0;
                            if (caps != null)
                                foreach (var name in caps.Capabilities()) { outList.Add(new() { ["name"] = name, ["uri"] = caps.CapabilityURI(name)?.ToString() }); n++; }
                            sims.Add(new() { ["name"] = sim.Name, ["ip"] = sim.IPEndPoint?.ToString(), ["caps"] = n, ["seed"] = caps?.SeedCapsURI?.ToString(), ["eq"] = caps?.IsEventQueueRunning });
                        }
                        return new() { ["ok"] = true, ["sims"] = sims, ["n"] = outList.Count, ["caps"] = outList };
                    }

                    case "ping":
                        return new() { ["ok"] = true, ["pong"] = true };

                    case "whoami":
                        return new() { ["ok"] = true, ["agent"] = agentId.ToString(), ["name"] = agentName, ["root"] = rootFolderId, ["uri"] = loginUri, ["ais"] = client!.AisClient.IsAvailable };

                    case "list":
                    {
                        string id = S("folder");
                        InventoryBase? folder;
                        if (string.IsNullOrEmpty(id) || id == "root")
                            folder = client!.Inventory.Store.RootFolder;
                        else
                            folder = Find(id);
                        if (folder == null) return new() { ["ok"] = false, ["error"] = "folder not found: " + id };
                        return await ListFolder(folder);
                    }

                    case "info":
                    {
                        var b = Find(S("id"));
                        if (b == null) return new() { ["ok"] = false, ["error"] = "not found: " + S("id") };
                        return new() { ["ok"] = true, ["entry"] = Entry(b) };
                    }

                    case "mkdir":
                    {
                        var parent = (S("parent") is "" or "root") ? client!.Inventory.Store.RootFolder : Find(S("parent"));
                        if (parent == null) return new() { ["ok"] = false, ["error"] = "parent not found" };
                        string name = S("name");
                        if (string.IsNullOrWhiteSpace(name)) return new() { ["ok"] = false, ["error"] = "name required" };
                        var id = client!.Inventory.CreateFolder(parent.UUID, name);
                        bool seen = false;
                        var sw2 = System.Diagnostics.Stopwatch.StartNew();
                        while (sw2.ElapsedMilliseconds < 8000 && !seen)
                        {
                            await Task.Delay(400);
                            seen = await FolderHas(parent.UUID, id);
                        }
                        return new() { ["ok"] = true, ["id"] = id.ToString(), ["name"] = name, ["confirmed"] = seen };
                    }

                    case "rename":
                    {
                        var b = Find(S("id"));
                        if (b == null) return new() { ["ok"] = false, ["error"] = "not found: " + S("id") };
                        string name = S("name");
                        if (string.IsNullOrWhiteSpace(name)) return new() { ["ok"] = false, ["error"] = "name required" };
                        string old = b.Name;
                        b.Name = name;
                        if (b is InventoryItem it)
                        {
                            client!.Inventory.RequestUpdateItem(it);
                            await Task.Delay(900);
                        }
                        else if (b is InventoryFolder fo)
                        {
                            client!.Inventory.UpdateFolderProperties(fo.UUID, fo.ParentUUID, name, fo.PreferredType);
                            await WaitFolder(fo.UUID, 6000);
                        }
                        return new() { ["ok"] = true, ["id"] = b.UUID.ToString(), ["old"] = old, ["name"] = name };
                    }

                    case "move":
                    {
                        string destId = S("dest");
                        var dest = (destId is "" or "root") ? client!.Inventory.Store.RootFolder : Find(destId);
                        if (dest == null) return new() { ["ok"] = false, ["error"] = "dest not found: " + destId };
                        var moved = new List<string>();
                        var errs = new List<string>();
                        foreach (var id in Ids("ids"))
                        {
                            var b = Find(id);
                            if (b == null) { errs.Add("not found " + id); continue; }
                            if (b.UUID == dest.UUID) { errs.Add("cannot move into itself " + id); continue; }
                            try
                            {
                                if (b is InventoryFolder fo)
                                {
                                    if (fo.UUID == client!.Inventory.Store.RootFolder?.UUID) { errs.Add("cannot move root"); continue; }
                                    await client!.Inventory.MoveFolderAsync(fo.UUID, dest.UUID, CancellationToken.None);
                                    await Task.Delay(700);
                                }
                                else
                                {
                                    await client!.Inventory.MoveItemAsync(b.UUID, dest.UUID, CancellationToken.None);
                                    await Task.Delay(400);
                                }
                                moved.Add(id);
                            }
                            catch (Exception ex) { errs.Add(id + ": " + ex.Message); }
                        }
                        return new() { ["ok"] = errs.Count == 0, ["moved"] = moved, ["errors"] = errs, ["dest"] = dest.UUID.ToString() };
                    }

                    case "delete":
                    {
                        var done = new List<string>();
                        var errs = new List<string>();
                        foreach (var id in Ids("ids"))
                        {
                            var b = Find(id);
                            if (b == null) { errs.Add("not found " + id); continue; }
                            var parentId = b.ParentUUID;
                            bool isFolder = b is InventoryFolder;
                            if (isFolder && b.UUID == client!.Inventory.Store.RootFolder?.UUID) { errs.Add("cannot delete root"); continue; }
                            try
                            {
                                var checkParent = parentId;
                                if (isFolder)
                                {
                                    // OpenSim XInventoryService.DeleteFolders yalnizca parent'i Trash/Lost&Found olan klasoru siler
                                    // (SL'de de izleyici once cop'e tasir, sonra cop bosaltilir) -> once Trash'e tasi
                                    var trashId = client!.Inventory.FindFolderForType(FolderType.Trash);
                                    if (trashId != UUID.Zero && parentId != trashId)
                                    {
                                        await client.Inventory.MoveFolderAsync(b.UUID, trashId, CancellationToken.None);
                                        await Task.Delay(800);
                                        checkParent = trashId;
                                    }
                                    await client.Inventory.RemoveFolderAsync(b.UUID, CancellationToken.None);
                                }
                                else await client!.Inventory.RemoveItemAsync(b.UUID, CancellationToken.None);
                                await Task.Delay(900);
                                bool still = await FolderHas(checkParent, b.UUID);
                                if (still)
                                {
                                    // lib paketi bazi grid'lerde yutuluyor (ItemData[0]=UUID.Zero) -> bos ItemData ile dene
                                    SendRawRemove(isFolder ? UUID.Zero : b.UUID, isFolder ? b.UUID : UUID.Zero);
                                    await Task.Delay(1200);
                                    still = await FolderHas(checkParent, b.UUID);
                                }
                                if (still) errs.Add("server did not remove " + id);
                                else done.Add(id);
                            }
                            catch (Exception ex) { errs.Add(id + ": " + ex.Message); }
                        }
                        return new() { ["ok"] = errs.Count == 0, ["deleted"] = done, ["errors"] = errs };
                    }

                    case "mkscript":
                    {
                        var parent = (S("parent") is "" or "root") ? client!.Inventory.Store.RootFolder : Find(S("parent"));
                        if (parent == null) return new() { ["ok"] = false, ["error"] = "parent not found" };
                        string cname = S("name");
                        if (cname.Length == 0) cname = "slfm-test.lsl";
                        var it = await client!.Inventory.CreateScriptAsync(parent.UUID, cname, "slfm test", LibreMetaverse.ScriptSubtype.Lsl, PermissionMask.All, CancellationToken.None);
                        await Task.Delay(1200);
                        return new() { ["ok"] = it != null, ["id"] = it?.UUID.ToString(), ["name"] = it?.Name };
                    }

                    case "purge":
                    {
                        var b = Find(S("id"));
                        if (b == null || b is not InventoryFolder fo) return new() { ["ok"] = false, ["error"] = "folder not found" };
                        await client!.Inventory.RemoveDescendantsAsync(fo.UUID, CancellationToken.None);
                        await Task.Delay(2500);
                        var after = await ListFolder(fo);
                        return new() { ["ok"] = true, ["remaining"] = after["count"], ["names"] = ((List<Dictionary<string, object?>>)after["entries"]!).Select(x => x["name"]).ToList() };
                    }

                    case "copy":
                    {
                        string destId = S("dest");
                        var dest = (destId is "" or "root") ? client!.Inventory.Store.RootFolder : Find(destId);
                        if (dest == null) return new() { ["ok"] = false, ["error"] = "dest not found: " + destId };
                        var b = Find(S("id"));
                        if (b == null || b is not InventoryItem it) return new() { ["ok"] = false, ["error"] = "item not found (copy is item-only): " + S("id") };
                        string nm = S("name");
                        string newName = nm.Length > 0 ? nm : it.Name;
                        var res = await client!.Inventory.CopyItemAsync(it.UUID, dest.UUID, newName, CancellationToken.None);
                        if (res == null) return new() { ["ok"] = false, ["error"] = "copy failed (no-copy item?)" };
                        return new() { ["ok"] = true, ["id"] = res.UUID.ToString(), ["name"] = res.Name };
                    }

                    case "find":
                    {
                        string term = S("term").ToLowerInvariant();
                        var hits = new List<Dictionary<string, object?>>();
                        var store = client!.Inventory.Store;
                        void Walk(InventoryFolder f, string path)
                        {
                            foreach (var c in store.GetContents(f))
                            {
                                if (c is InventoryFolder sf)
                                {
                                    string p = path + "/" + sf.Name;
                                    if (sf.Name.ToLowerInvariant().Contains(term)) hits.Add(new() { ["id"] = sf.UUID.ToString(), ["name"] = sf.Name, ["kind"] = "folder", ["path"] = p, ["parent"] = f.UUID.ToString() });
                                    Walk(sf, p);
                                }
                                else if (c is InventoryItem ii)
                                {
                                    if (ii.Name.ToLowerInvariant().Contains(term))
                                        hits.Add(new() { ["id"] = ii.UUID.ToString(), ["name"] = ii.Name, ["kind"] = "item", ["type"] = ii.AssetType.ToString(), ["path"] = path, ["parent"] = f.UUID.ToString() });
                                }
                            }
                        }
                        var root = store.RootFolder;
                        if (root != null) Walk(root, "");
                        return new() { ["ok"] = true, ["term"] = term, ["count"] = hits.Count, ["hits"] = hits.Take(200).ToList(), ["truncated"] = hits.Count > 200 };
                    }

                    case "readasset":
                    {
                        // Notecard / LSLText source for one inventory item (agent inventory).
                        // SL gives scripts asset UUID zero -> must request through the inventory-item
                        // source (SourceType.SimInventoryItem, 100-byte param with the item UUID),
                        // exactly what the viewer's LLAssetStorage::getInvItemAsset does.
                        var b = Find(S("id"));
                        if (b == null && UUID.TryParse(S("id"), out var rqItem))
                        {
                            // cached-scan items are not in the live store -> ask the server for this one item
                            try
                            {
                                var fetched = await client!.Inventory.FetchItemAsync(rqItem, agentId, CancellationToken.None);
                                if (fetched != null) { Known[S("id")] = fetched; b = fetched; }
                            }
                            catch (Exception ex) { Log("fetch item: " + ex.Message); }
                        }
                        if (b is not InventoryItem it) return new() { ["ok"] = false, ["error"] = "item not found: " + S("id") };
                        if (it.AssetType != AssetType.Notecard && it.AssetType != AssetType.LSLText)
                            return new() { ["ok"] = false, ["error"] = "not a notecard or script: " + it.AssetType };
                        using var actx = new CancellationTokenSource(TimeSpan.FromSeconds(45));
                        LibreMetaverse.Assets.Asset? asset;
                        try { asset = await client!.Assets.RequestInventoryAssetAsync(it, true, UUID.Random(), actx.Token); }
                        catch (OperationCanceledException) { return new() { ["ok"] = false, ["error"] = "asset download timed out" }; }
                        if (asset == null || asset.AssetData == null || asset.AssetData.Length == 0)
                            return new() { ["ok"] = false, ["error"] = "asset download failed (permission or empty asset)", ["type"] = it.AssetType.ToString() };
                        string text;
                        if (it.AssetType == AssetType.Notecard)
                        {
                            string? body = null;
                            try
                            {
                                var nc = new LibreMetaverse.Assets.AssetNotecard { AssetData = asset.AssetData };
                                nc.Decode();
                                body = nc.BodyText;
                            }
                            catch (Exception ex) { Log("notecard decode: " + ex.Message); }
                            text = body ?? System.Text.Encoding.UTF8.GetString(asset.AssetData);
                        }
                        else
                        {
                            text = System.Text.Encoding.UTF8.GetString(asset.AssetData);
                        }
                        if (text.Length > 0 && text[0] == '\uFEFF') text = text.Substring(1);
                        return new() { ["ok"] = true, ["id"] = it.UUID.ToString(), ["name"] = it.Name, ["type"] = it.AssetType.ToString(), ["bytes"] = asset.AssetData.Length, ["text"] = text };
                    }

                    case "quit":
                        return new() { ["ok"] = true, ["bye"] = true };

                    default:
                        return new() { ["ok"] = false, ["error"] = "unknown op: " + op };
                }
            }
            catch (OperationCanceledException) { return new() { ["ok"] = false, ["error"] = "cancelled/timeout" }; }
            catch (Exception ex) { return new() { ["ok"] = false, ["error"] = ex.GetType().Name + ": " + ex.Message }; }
        }

        static async Task<int> Main(string[] args)
        {
            string? credsPath = null;
            List<string> rest = new();
            for (int i = 0; i < args.Length; i++)
            {
                if (args[i] == "--creds" && i + 1 < args.Length) credsPath = args[++i];
                else rest.Add(args[i]);
            }
            if (credsPath == null) { Console.Error.WriteLine("usage: slfm-bridge --creds <creds.json> [--rpc] | [--op <op> --k v ...]"); return 2; }

            string uri, first, last, password;
            try
            {
                using var doc = JsonDocument.Parse(File.ReadAllText(credsPath));
                var r = doc.RootElement;
                uri = r.GetProperty("uri").GetString()!;
                string user = r.GetProperty("user").GetString()!;
                password = r.GetProperty("pass").GetString()!;
                var parts = user.Trim().Split(' ', 2);
                first = parts[0]; last = parts.Length > 1 ? parts[1] : "";
            }
            catch (Exception ex) { Emit(new Dictionary<string, object?> { ["ready"] = false, ["error"] = "creds: " + ex.Message }); return 2; }

            Logger.SetLoggerFactory(new ErrLoggerFactory(), "slfm");
            client = new GridClient();
            loginUri = uri;
            var lp = client.Network.DefaultLoginParams(first, last, password, "SLFM", "1.0.0");
            lp.URI = uri;
            lp.AgreeToTos = true;
            lp.ReadCritical = true;

            Log("login " + uri + " as " + first + " " + last);
            bool ok;
            using (var cts = new CancellationTokenSource(TimeSpan.FromSeconds(60)))
            {
                try { ok = await client.Network.LoginAsync(lp, cts.Token); }
                catch (Exception ex) { Emit(new Dictionary<string, object?> { ["ready"] = false, ["error"] = "login: " + ex.Message }); return 1; }
            }
            if (!ok)
            {
                Emit(new Dictionary<string, object?> { ["ready"] = false, ["error"] = "login failed: " + client.Network.LoginMessage, ["key"] = client.Network.LoginErrorKey });
                return 1;
            }
            agentId = client.Self.AgentID;
            agentName = client.Self.Name ?? (first + " " + last);
            Log("logged in agent=" + agentId + " name=" + agentName);

            var sw = System.Diagnostics.Stopwatch.StartNew();
            while (client.Inventory.Store.RootFolder == null && sw.ElapsedMilliseconds < 20000)
                await Task.Delay(200);
            var root = client.Inventory.Store.RootFolder;
            rootFolderId = root?.UUID.ToString() ?? "";
            Log("root=" + rootFolderId + " storeCount=" + client.Inventory.Store.Count);

            if (root == null)
            {
                Emit(new Dictionary<string, object?> { ["ready"] = false, ["error"] = "root folder not received" });
                return 1;
            }

            // bolge cap'leri (FetchInventoryDescendents2 vb.) login'den hemen sonra hazir olmuyor;
            // ilk list cagrisi bos donmesin diye bekle
            var swCaps = System.Diagnostics.Stopwatch.StartNew();
            while (swCaps.ElapsedMilliseconds < 30000)
            {
                var sim = client.Network.CurrentSim ?? client.Network.Simulators.FirstOrDefault();
                if (sim?.Caps != null && sim.Caps.Capabilities().Count > 0) break;
                await Task.Delay(250);
            }
            Log("caps ready in " + swCaps.ElapsedMilliseconds + " ms");

            if (rest.Count == 0 || rest.Contains("--rpc"))
            {
                Emit(new Dictionary<string, object?> { ["ready"] = true, ["agent"] = agentId.ToString(), ["name"] = agentName, ["root"] = rootFolderId, ["uri"] = uri });
                string? line;
                while ((line = Console.In.ReadLine()) != null)
                {
                    if (line.Trim().Length == 0) continue;
                    Dictionary<string, JsonElement>? req;
                    try { req = JsonSerializer.Deserialize<Dictionary<string, JsonElement>>(line); }
                    catch (Exception ex) { Emit(new Dictionary<string, object?> { ["ok"] = false, ["error"] = "bad json: " + ex.Message }); continue; }
                    if (req == null) { Emit(new Dictionary<string, object?> { ["ok"] = false, ["error"] = "bad json" }); continue; }
                    var res = await Handle(req);
                    Emit(res);
                    if (req.TryGetValue("op", out var opEl) && opEl.GetString() == "quit") break;
                }
            }
            else
            {
                var tmp = new Dictionary<string, object?>();
                for (int i = 0; i < rest.Count; i++)
                {
                    string a = rest[i];
                    if (!a.StartsWith("--")) continue;
                    string k = a.Substring(2);
                    string v = i + 1 < rest.Count && !rest[i + 1].StartsWith("--") ? rest[++i] : "true";
                    if (k == "ids") tmp["ids"] = v.Split(',', StringSplitOptions.RemoveEmptyEntries);
                    else tmp[k] = v;
                }
                var json = JsonSerializer.Serialize(tmp);
                var req = JsonSerializer.Deserialize<Dictionary<string, JsonElement>>(json)!;
                Emit(await Handle(req));
            }

            try { client.Network.Logout(); } catch { }
            return 0;
        }
    }
}
