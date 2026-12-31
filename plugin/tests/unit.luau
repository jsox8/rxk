local fs = require("@lune/fs")
local luau = require("@lune/luau")
local process = require("@lune/process")
local roblox = require("@lune/roblox")
local task = require("@lune/task")

local Session = require("../src/Session")
local Tree = require("../src/Tree")
local View = require("../src/View")
local support = require("./support")

local hash = support.hash
local instance = support.instance
local ROOT = { "ReplicatedStorage", "RxkDemo" }

local function path(...)
	return { "ReplicatedStorage", "RxkDemo", ... }
end

local function scope(...)
	local paths = {}
	for index, name in { ... } do
		paths[index] = path(name)
	end
	return { anchors = { ROOT }, paths = paths }
end

local function create(at, source)
	return {
		p = at,
		kind = "create",
		c = if source then "ModuleScript" else "Folder",
		after = if source then hash(source) else nil,
		source = source,
	}
end

local function update(at, before, after)
	return {
		p = at,
		kind = "update",
		c = "ModuleScript",
		before = hash(before),
		after = hash(after),
		source = after,
	}
end

local function remove(at, before)
	return {
		p = at,
		kind = "remove",
		c = if before then "ModuleScript" else "Folder",
		before = if before then hash(before) else nil,
	}
end

local function always() end

local function equal(actual, expected, what)
	if actual ~= expected then
		error(`{what or "value"}: expected {tostring(expected)}, got {tostring(actual)}`, 2)
	end
end

local function demo()
	local world = support.world()
	world.balance = instance("ModuleScript", "Balance", world.root, "return 100\n")
	world.shared = instance("ModuleScript", "Shared", world.root, 'return "same"\n')
	world.legacy = instance("ModuleScript", "Legacy", world.root, "return 1\n")
	world.note = instance("StringValue", "DesignerNote", world.root)
	return world
end

local SWITCH = {
	create(path("Pack")),
	create(path("Pack", "Crit"), "return 2\n"),
	update(path("Balance"), "return 100\n", "return 250\n"),
	remove(path("Legacy"), "return 1\n"),
}

local function untouched(world)
	equal(world.balance.Source, "return 100\n", "Balance")
	equal(world.legacy.Parent, world.root, "Legacy parent")
	equal(world.root:FindFirstChild("Pack"), nil, "Pack")
	equal(world.note.Parent, world.root, "DesignerNote parent")
end

local tests = {}

function tests.canonical_source_matches_the_daemon()
	equal(Tree.canonical("\239\187\191a\r\nb\rc\n"), "a\nb\nc\n")
	equal(Tree.canonical("a\r\r\nb"), "a\n\nb")
end

function tests.snapshot_reports_everything_under_the_managed_paths()
	local world = demo()
	world.balance.Source = "return 100\r\n"
	world.shared:SetAttribute("Owner", "designer")
	instance("Folder", "Hidden", world.note)
	instance("ModuleScript", "Child", world.legacy, "x")
	local nodes, conflicts = Tree.snapshot(world.editor, scope("Balance", "Shared", "Legacy", "DesignerNote"))
	equal(#conflicts, 0)
	local found = {}
	for _, node in nodes do
		found[table.concat(node.p, "/", 3)] = node
	end
	equal(found.Balance.d, hash("return 100\n"))
	equal(found.Shared.x, true)
	equal(found.Balance.x, nil)
	equal(found.DesignerNote.c, "StringValue")
	equal(found["DesignerNote/Hidden"], nil)
	equal(found["Legacy/Child"].d, hash("x"))
	nodes = Tree.snapshot(world.editor, scope("Balance", "Absent"))
	equal(#nodes, 1, "only what was asked for")
end

function tests.snapshot_blocks_a_missing_duplicate_or_wrong_root()
	local world = support.world()
	local function reasons()
		local _, conflicts = Tree.snapshot(world.editor, scope())
		return #conflicts
	end
	equal(reasons(), 0)
	local extra = instance("Folder", "RxkDemo", world.storage)
	equal(reasons(), 1)
	extra.Parent = nil
	world.root.Parent = nil
	equal(reasons(), 1)
	instance("Model", "RxkDemo", world.storage)
	equal(reasons(), 1)
end

function tests.apply_keeps_identity_and_uses_one_undo_step()
	local world = demo()
	local outcome = Tree.apply(world.editor, SWITCH, "rxk: combat", always)
	equal(outcome.ok, true, outcome.reason)
	equal(world.root:FindFirstChild("Balance"), world.balance)
	equal(world.balance.Source, "return 250\n")
	equal(world.root.Pack.Crit.Source, "return 2\n")
	equal(world.legacy.Parent, nil)
	equal(world.note.Parent, world.root)
	equal(#world.recordings, 1)
	equal(world.recordings[1].commit, true)
	equal(#Tree.readback(world.editor, SWITCH), 3)
end

function tests.apply_without_changes_leaves_no_undo_step()
	local world = demo()
	equal(Tree.apply(world.editor, {}, "nothing", always).ok, true)
	equal(#world.recordings, 0)
end

function tests.apply_works_when_studio_refuses_a_recording()
	local world = demo()
	world.editor.beginRecording = function()
		return nil
	end
	equal(Tree.apply(world.editor, SWITCH, "x", always).ok, true)
end

local function blocks(prepare, expected)
	local world = demo()
	prepare(world)
	local before = world.balance.Source
	local outcome = Tree.apply(world.editor, SWITCH, "x", always)
	equal(outcome.ok, false)
	equal(outcome.restored, true)
	equal(#outcome.conflicts, 1, "conflicts")
	equal(table.concat(outcome.conflicts[1].p, "/", 3), expected)
	equal(world.balance.Source, before)
	equal(world.legacy.Parent, world.root)
	equal(#world.recordings, 0)
end

function tests.preflight_blocks_before_any_write()
	blocks(function(world)
		world.balance.Source = "return 'mine'\n"
	end, "Balance")
	blocks(function(world)
		instance("Folder", "Pack", world.root)
	end, "Pack")
	blocks(function(world)
		instance("ModuleScript", "Balance", world.root, "copy")
	end, "Balance")
	blocks(function(world)
		instance("StringValue", "Note", world.legacy)
	end, "Legacy/Note")
	blocks(function(world)
		world.legacy:AddTag("Keep")
	end, "Legacy")
end

local function replace(at, was, class, before, after)
	return {
		p = at,
		kind = "replace",
		c = class,
		was = was,
		before = if before then hash(before) else nil,
		after = if after then hash(after) else nil,
		source = after,
	}
end

function tests.every_script_class_is_created_and_reported()
	local world = support.world()
	local ops = {}
	for _, class in { "Script", "LocalScript", "Script:Client", "Script:Server", "Script:Plugin" } do
		local op = create(path((string.gsub(class, ":", ""))), "return 1\n")
		op.c = class
		table.insert(ops, op)
	end
	local outcome = Tree.apply(world.editor, ops, "x", always)
	equal(outcome.ok, true, outcome.reason)
	equal(world.root.ScriptClient.ClassName, "Script")
	equal(world.root.ScriptClient.RunContext.Name, "Client")
	for index, node in Tree.readback(world.editor, ops) do
		equal(node.c, ops[index].c)
	end
	world.root.ScriptServer.RunContext = roblox.Enum.RunContext.Client
	outcome =
		Tree.apply(world.editor, { replace(ops[4].p, "Script:Server", "Script", "return 1\n") }, "x", always)
	equal(#outcome.conflicts, 1, "a changed RunContext is a Studio edit")
end

function tests.a_class_change_keeps_children_and_can_be_undone()
	local function pack()
		local world = support.world()
		world.pack = instance("Folder", "Pack", world.root)
		world.child = instance("ModuleScript", "Child", world.pack, "return 1\n")
		world.note = instance("StringValue", "Note", world.pack)
		return world
	end
	local ops = {
		replace(path("Pack"), "Folder", "ModuleScript", nil, "return {}\n"),
		update(path("Pack", "Child"), "return 1\n", "return 2\n"),
		create(path("Pack", "New"), "return 3\n"),
	}
	local world = pack()
	local outcome = Tree.apply(world.editor, ops, "x", always)
	equal(outcome.ok, true, outcome.reason)
	equal(world.root.Pack.ClassName, "ModuleScript")
	equal(world.child.Parent, world.root.Pack)
	equal(world.child.Source, "return 2\n")
	equal(world.root.Pack.New.Source, "return 3\n")
	equal(world.note.Parent, world.root.Pack)
	equal(world.pack.Parent, nil)

	world = pack()
	world.editor.updateSource = function()
		error("editor closed")
	end
	outcome = Tree.apply(world.editor, ops, "x", always)
	equal(outcome.ok, false)
	equal(outcome.restored, true)
	equal(world.root:FindFirstChild("Pack"), world.pack)
	equal(world.child.Parent, world.pack)
	equal(world.note.Parent, world.pack)

	world = pack()
	world.pack:SetAttribute("Owner", "designer")
	outcome = Tree.apply(world.editor, ops, "x", always)
	equal(#outcome.conflicts, 1)
	equal(world.pack.Parent, world.root)
end

function tests.a_failure_midway_restores_the_before_images()
	for _, fails in { "create", "update", "remove", "guard" } do
		local world = demo()
		local calls = 0
		local guard = always
		if fails == "guard" then
			guard = function()
				calls += 1
				return if calls > 4 then "a playtest started" else nil
			end
		elseif fails == "create" then
			local original = world.editor.create
			world.editor.create = function(class)
				if class == "ModuleScript" then
					error("no")
				end
				return original(class)
			end
		elseif fails == "update" then
			world.editor.updateSource = function()
				error("editor closed")
			end
		else
			local original = world.editor.updateSource
			world.editor.updateSource = function(target, callback)
				original(target, callback)
				world.legacy.Source = "return 'typed'\n"
			end
		end
		local outcome = Tree.apply(world.editor, SWITCH, "x", guard)
		equal(outcome.ok, false, fails)
		equal(world.recordings[1].commit, false, fails)
		if fails == "remove" then
			equal(outcome.restored, false, "a developer edit remains")
			equal(world.legacy.Source, "return 'typed'\n")
		else
			equal(outcome.restored, true, fails)
		end
		untouched(world)
	end
end

function tests.restoring_accepts_what_studio_already_cancelled()
	local world = demo()
	world.editor.finishRecording = function(_, commit)
		equal(commit, false)
		world.balance.Source = "return 100\n"
		world.root.Pack.Parent = nil
	end
	local calls = 0
	local outcome = Tree.apply(world.editor, SWITCH, "x", function()
		calls += 1
		return if calls > 4 then "stop" else nil
	end)
	equal(outcome.ok, false)
	equal(outcome.restored, true)
	untouched(world)
end

function tests.an_edit_racing_the_write_is_kept()
	local world = demo()
	world.editor.updateSource = function(target, callback)
		target.Source = "return 'typed'\n"
		equal(callback(target.Source), nil)
	end
	local outcome = Tree.apply(world.editor, SWITCH, "x", always)
	equal(outcome.ok, false)
	equal(outcome.restored, false)
	equal(world.balance.Source, "return 'typed'\n")
	equal(world.legacy.Parent, world.root)
end

function tests.a_silently_ignored_write_is_not_success()
	local world = demo()
	world.editor.updateSource = function(target, callback)
		callback(target.Source)
	end
	local outcome = Tree.apply(world.editor, SWITCH, "x", always)
	equal(outcome.ok, false)
	equal(outcome.restored, true)
	untouched(world)
end

local TOKEN = string.rep("ab", 32)

local function connected(overrides)
	local world = demo()
	local peer = { world = world, sent = {}, waits = {}, attempts = 0 }
	overrides = overrides or {}
	overrides.wait = function(seconds)
		table.insert(peer.waits, seconds)
		task.wait(if seconds > 3 then 1000 else 0)
	end
	overrides.connect = overrides.connect
		or function(onMessage, onClosed)
			peer.attempts += 1
			peer.sent = {}
			peer.receive = function(message)
				onMessage(support.encode(message))
			end
			peer.drop = onClosed
			return {
				send = function(text)
					table.insert(peer.sent, support.decode(text))
				end,
				close = always,
			}
		end
	peer.host = support.host(world, overrides)
	peer.host.savePairing({ id = "p1", token = TOKEN })
	peer.session = Session.new(peer.host, Tree, always)

	function peer.last()
		return peer.sent[#peer.sent]
	end

	function peer.welcome(epoch, secret)
		local nonce = string.rep("s", 32)
		peer.receive({ t = "challenge", protocol = 2, nonce = nonce, probes = { "" } })
		local proof = peer.session:proof("daemon", secret or TOKEN, peer.sent[1].nonce, nonce)
		peer.receive({
			t = "welcome",
			proof = proof,
			epoch = epoch or "e1",
		})
	end

	function peer.apply(ctx, ops, total)
		local full =
			{ target = "demo", session = "window-1", place = "0", epoch = "e1", generation = 1, op = "1" }
		for key, value in ctx do
			full[key] = value
		end
		peer.receive({
			t = "apply",
			ctx = full,
			ops = ops,
			total = total or #ops,
			label = "x",
			anchors = { ROOT },
			paths = { path("Balance") },
			full = true,
		})
		return peer.last()
	end

	return peer
end

function tests.nothing_connects_before_pairing()
	local peer = connected()
	peer.host.savePairing(nil)
	task.spawn(peer.session.run, peer.session)
	task.wait(0.05)
	equal(peer.attempts, 0)
	equal(peer.session.link, "unpaired")
	peer.session:pair(" abcd-efgh ")
	equal(peer.attempts, 1)
	equal(peer.sent[1].t, "hello")
	equal(peer.sent[1].pairing, nil)
	local nonce = string.rep("s", 32)
	peer.receive({ t = "challenge", protocol = 2, nonce = nonce, probes = { "abc" } })
	local auth = peer.last()
	equal(auth.proof, peer.session:proof("studio", "ABCDEFGH", peer.sent[1].nonce, nonce))
	equal(auth.digests[1], "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85")
	peer.receive({ t = "rejected", problem = { code = "auth", message = "wrong code" } })
	task.wait(0.05)
	equal(peer.attempts, 1)
	equal(peer.session.link, "unpaired")
	equal(peer.session.notice, "wrong code")
end

function tests.an_impostor_on_the_port_cannot_send_operations()
	local peer = connected()
	task.spawn(peer.session.run, peer.session)
	peer.receive({ t = "apply", ops = SWITCH })
	untouched(peer.world)
	task.wait(0.05)
	peer.welcome("e1", "not the token")
	equal(peer.session.link ~= "connected", true)
	equal(peer.session.notice, "Another program is using rxk's port.")
	untouched(peer.world)
end

function tests.late_messages_never_write()
	local peer = connected()
	task.spawn(peer.session.run, peer.session)
	peer.welcome()
	equal(peer.apply({ generation = 5 }, {}).t, "nodes")
	for _, ctx in
		{
			{ generation = 4 },
			{ generation = 5, epoch = "old" },
			{ generation = 5, session = "window-2" },
			{ generation = 5, place = "9" },
		}
	do
		local reply = peer.apply(ctx, SWITCH)
		equal(reply.t, "failed")
		equal(reply.restored, true)
		untouched(peer.world)
	end
	local reply = peer.apply({ generation = 5 }, SWITCH, 9)
	equal(reply.reason, "the transfer was incomplete")
	untouched(peer.world)
	equal(peer.apply({ generation = 7 }, SWITCH).t, "nodes")
	equal(peer.world.balance.Source, "return 250\n")
	local late = update(path("Balance"), "return 250\n", "return 1\n")
	equal(peer.apply({ generation = 6 }, { late }).t, "failed")
	peer.drop()
	task.wait(0.05)
	peer.welcome()
	equal(peer.apply({ generation = 6 }, { late }).t, "failed")
	equal(peer.world.balance.Source, "return 250\n")
end

function tests.staged_operations_do_not_survive_a_disconnect()
	local peer = connected()
	task.spawn(peer.session.run, peer.session)
	peer.welcome()
	local ctx = { target = "demo", session = "window-1", place = "0", epoch = "e1", generation = 1, op = "1" }
	peer.receive({ t = "stage", ctx = ctx, ops = { SWITCH[1], SWITCH[2] } })
	equal(peer.last().t, "staged")
	peer.drop()
	task.wait(0.05)
	peer.welcome()
	equal(peer.apply({}, { SWITCH[3], SWITCH[4] }, 4).t, "failed")
	untouched(peer.world)
	peer.receive({ t = "stage", ctx = ctx, ops = { SWITCH[1], SWITCH[2] } })
	equal(peer.apply({}, { SWITCH[3], SWITCH[4] }, 4).t, "nodes")
end

function tests.a_playtest_blocks_writes_inside_the_plugin()
	local edit = true
	local peer = connected({
		isEdit = function()
			return edit
		end,
	})
	task.spawn(peer.session.run, peer.session)
	peer.welcome()
	edit = false
	peer.session:modeChanged()
	equal(peer.last().t, "mode")
	equal(peer.last().edit, false)
	equal(peer.apply({}, SWITCH).reason, "a playtest started")
	untouched(peer.world)
	peer.receive({ t = "ping" })
	equal(peer.last().t, "pong")
end

function tests.retries_are_capped_and_run_one_at_a_time()
	local peer
	local attempts, open, most = 0, 0, 0
	peer = connected({
		random = function()
			return 1
		end,
		connect = function()
			attempts += 1
			open += 1
			most = math.max(most, open)
			task.wait(0)
			open -= 1
			return nil
		end,
	})
	task.spawn(peer.session.run, peer.session)
	while attempts < 9 do
		task.wait(0)
	end
	peer.session:stop()
	equal(most, 1)
	equal(math.max(table.unpack(peer.waits)), 3)
	equal(peer.waits[1], 0.25)
end

local function panel(state, extra)
	local status = {
		target = "demo",
		state = state,
		place = "Test Place",
		active = { id = "a", label = "main" },
		previous = { id = "b", label = "combat" },
		revision = 3,
		paused = state == "paused",
	}
	for key, value in extra or {} do
		status[key] = value
	end
	local worktree = {
		id = "b",
		label = "combat",
		path = "/Users/x/work trees/combat",
		dirty = true,
		build = { state = "failed" },
		active = false,
		previous = true,
	}
	return { link = "connected", window = "active", status = status, worktrees = { worktree } }
end

function tests.a_window_without_a_target_waits_for_a_choice()
	local peer = connected()
	task.spawn(peer.session.run, peer.session)
	peer.welcome()
	local targets = { { name = "lobby", placeId = "100001" }, { name = "match" } }
	peer.receive({ t = "choose", targets = targets })
	local controller = View.controller(peer.session, always)
	local model = View.describe(peer.session, controller.choice)
	equal(model.header, "Which target is this window?")
	equal(#model.rows, 2)
	equal(model.rows[1].detail, "only place 100001")
	equal(model.rows[2].title, "Use for match")
	for name, button in model.buttons do
		equal(button.enabled and name ~= "Paths", false, name)
	end
	controller.select("match")
	equal(peer.last().request.method, "claim")
	equal(peer.last().target, "match")
	peer.receive({ t = "state", status = panel("idle").status, window = "active", worktrees = {} })
	equal(peer.session.targets, nil)
	equal(string.find(View.describe(peer.session, controller.choice).header, "Target: demo", 1, true), 1)
end

function tests.a_lost_connection_fails_open_requests()
	local peer = connected()
	task.spawn(peer.session.run, peer.session)
	peer.welcome()
	local problem
	peer.session:request({ method = "status" }, function(_, reason)
		problem = reason
	end)
	equal(peer.last().request.method, "status")
	peer.drop()
	equal(problem.code, "disconnected")
end

local PREVIEW = {
	token = "t",
	from = { id = "a", label = "main" },
	to = { id = "b", label = "combat" },
	create = 1,
	update = 1,
	remove = 1,
	unchanged = 1,
	changes = { { kind = "remove", path = "ReplicatedStorage.RxkDemo.Legacy" } },
	hidden_changes = 0,
	conflicts = {},
}

function tests.the_panel_only_offers_what_is_possible()
	local function offers(session, choice)
		local buttons = View.describe(session, choice).buttons
		return buttons.Switch.enabled, buttons.Previous.enabled
	end
	local choice = { expanded = false, selected = "b", preview = PREVIEW }
	local switch, previous = offers(panel("verified"), choice)
	equal(switch, true)
	equal(previous, true)
	for _, state in { "playtest", "paused", "disconnected", "recovering", "switching", "syncing" } do
		switch, previous = offers(panel(state), choice)
		equal(switch, false, state)
		equal(previous, false, state)
	end
	equal(offers(panel("verified"), { expanded = false, preview = PREVIEW, busy = "x" }), false)
	equal(offers(panel("verified"), { expanded = false }), false)
	local blocked = table.clone(PREVIEW)
	blocked.conflicts = { "RxkDemo.Balance: edited" }
	equal(offers(panel("verified"), { expanded = false, preview = blocked }), false)
	equal(offers({ link = "retrying", worktrees = {} }, choice), false)
end

function tests.the_panel_describes_state_in_words()
	local session = panel("switching", { step = "applying" })
	local model = View.describe(session, { expanded = true, selected = "b", preview = PREVIEW })
	equal(
		model.header,
		"Target: demo\nPlace: Test Place\nActive: main\nState: Switching: applying\nVerified revision: 3"
	)
	equal(model.rows[1].title, "○ combat")
	equal(model.rows[1].detail, "…/work trees/combat · uncommitted changes · BUILD FAILED · previous")
	equal(
		model.preview,
		"main → combat\n1 create, 1 update, 1 remove, 1 unchanged\n- ReplicatedStorage.RxkDemo.Legacy"
	)
	equal(model.buttons.Previous.text, "Previous: combat")
	session = panel("blocked", {
		problem = { message = "Edited in Studio", paths = { "A.B" }, action = "Undo it." },
	})
	model = View.describe(session, { expanded = false })
	equal(model.message, "Edited in Studio\nA.B\nUndo it.")
	equal(model.buttons.Retry.visible, true)
end

function tests.an_unused_window_says_so_and_only_offers_to_take_over()
	local session = panel("verified", { lastFailure = { message = "old failure" } })
	session.window = "available"
	local requests = 0
	function session:request()
		requests += 1
	end
	local model = View.describe(session, { expanded = false })
	equal(model.header, "Target: demo\nIn use: Test Place\nActive: main")
	equal(model.message, "rxk is not writing to this window.")
	equal(model.hasProblem, false)
	equal(model.preview, "")
	equal(model.buttons.Claim.enabled, true)
	equal(model.buttons.Claim.text, "Use this window and write main")
	equal(model.buttons.Retry.visible, false)
	local controller = View.controller(session, always)
	controller.select("b")
	controller.press("Switch")
	equal(requests, 0)
	controller.press("Claim")
	equal(requests, 1)
end

function tests.selecting_previews_and_an_outdated_preview_is_replaced()
	local session = panel("verified")
	local requests = {}
	function session:request(request, answer)
		table.insert(requests, { request = request, answer = answer })
	end
	local controller = View.controller(session, always)
	controller.select("b")
	equal(requests[1].request.method, "preview")
	controller.select("b")
	controller.press("Previous")
	equal(#requests, 1, "requests while busy")
	requests[1].answer(PREVIEW)
	controller.press("Switch")
	equal(requests[2].request.method, "switch")
	equal(requests[2].request.token, "t")
	local fresh = table.clone(PREVIEW)
	fresh.token = "u"
	requests[2].answer(nil, { code = "preview_outdated", message = "changed", preview = fresh })
	controller.press("Switch")
	equal(requests[3].request.token, "u")
	requests[3].answer({})
	equal(controller.choice.selected, nil)
end

function tests.taking_over_needs_the_list_to_be_open()
	local session = panel("idle")
	local requests = {}
	function session:request(request, answer)
		table.insert(requests, { request = request, answer = answer })
	end
	local preview = table.clone(PREVIEW)
	preview.changes = {}
	preview.matching = 3
	preview.matching_paths = { "A.B", "A.C" }
	local controller = View.controller(session, always)
	controller.select("b")
	requests[1].answer(preview)
	controller.press("TakeOver")
	equal(#requests, 1, "requests before the list is shown")
	local model = View.describe(session, controller.choice)
	equal(model.buttons.TakeOver.visible, false)
	equal(model.buttons.Paths.visible, true)
	equal(string.find(model.preview, "A.B", 1, true), nil)

	controller.press("Paths")
	model = View.describe(session, controller.choice)
	equal(model.buttons.TakeOver.text, "Switch and take over 3 identical")
	equal(string.find(model.preview, "= A.B\n= A.C\n… and 1 more", 1, true) ~= nil, true, model.preview)
	local blocked = table.clone(preview)
	blocked.conflicts = { "A.D: differs" }
	equal(View.describe(session, { expanded = true, preview = blocked }).buttons.TakeOver.enabled, false)

	controller.press("TakeOver")
	equal(requests[2].request.take_over, true)
	equal(requests[2].request.token, "t")
	requests[2].answer({})
	controller.select("b")
	requests[3].answer(PREVIEW)
	equal(View.describe(session, controller.choice).buttons.TakeOver.visible, false)
	controller.press("Switch")
	equal(requests[4].request.take_over, false)
end

local function signal()
	local callbacks = {}
	return {
		Connect = function(_, callback)
			table.insert(callbacks, callback)
		end,
		fire = function(...)
			for _, callback in callbacks do
				callback(...)
			end
		end,
	}
end

local function mount(session)
	local signals = {}
	local function eventOf(object, name)
		signals[object] = signals[object] or {}
		signals[object][name] = signals[object][name] or signal()
		return signals[object][name]
	end
	for class, event in { GuiButton = "Activated", TextBox = "FocusLost" } do
		roblox.implementProperty(class, event, function(object)
			return eventOf(object, event)
		end)
	end
	roblox.implementMethod("Instance", "GetPropertyChangedSignal", function(object, name)
		return eventOf(object, name)
	end)

	local palette = 0
	local studio = {
		ThemeChanged = signal(),
		Theme = {
			GetColor = function(_, color)
				equal(tostring(color.EnumType), "Enum.StudioStyleGuideColor")
				return roblox.Color3.new(palette, palette, palette)
			end,
		},
	}
	local widget = roblox.Instance.new("DockWidgetPluginGui")
	widget.Enabled = false
	local toggle = { Click = signal(), SetActive = always }
	local plugin = {
		CreateDockWidgetPluginGuiAsync = function(_, id)
			equal(id, "rxkWorktrees")
			return widget
		end,
		CreateToolbar = function()
			return {
				CreateButton = function()
					return toggle
				end,
			}
		end,
	}
	local view = luau.load(fs.readFile("plugin/src/View.luau"), {
		debugName = "View",
		environment = {
			Enum = roblox.Enum,
			Instance = roblox.Instance,
			UDim = roblox.UDim,
			UDim2 = roblox.UDim2,
			DockWidgetPluginGuiInfo = {
				new = function(state)
					equal(tostring(state.EnumType), "Enum.InitialDockState")
				end,
			},
			settings = function()
				return { Studio = studio }
			end,
		},
	})()
	local render = view.mount(plugin, session)
	local page = widget:GetChildren()[1]
	return {
		page = page,
		widget = widget,
		toggle = toggle,
		render = render,
		click = function(object)
			eventOf(object, "Activated").fire()
		end,
		enter = function(text)
			page.PairingCode.Text = text
			eventOf(page.PairingCode, "FocusLost").fire(true)
		end,
		recolor = function()
			palette = 1
			studio.ThemeChanged.fire()
		end,
	}
end

function tests.the_drawn_panel_pairs_previews_switches_and_follows_the_theme()
	local session = { link = "unpaired", worktrees = {} }
	local code, requests = nil, {}
	function session:pair(text)
		code = text
	end
	function session:request(request, answer)
		table.insert(requests, { request = request, answer = answer })
	end
	local drawn = mount(session)
	local page = drawn.page
	drawn.toggle.Click.fire()
	equal(drawn.widget.Enabled, true)
	equal(page.PairingCode.Visible, true)
	equal(page.Switch.Active, false)
	drawn.enter("ABCD2345")
	equal(code, "ABCD2345")
	equal(page.PairingCode.Text, "")

	local other = panel("verified")
	table.insert(other.worktrees, 1, table.clone(other.worktrees[1]))
	other.worktrees[1].id, other.worktrees[1].label = "a", "main"
	for key, value in other do
		session[key] = value
	end
	drawn.render(session)
	equal(page.PairingCode.Visible, false)
	equal(#page.Worktrees:GetChildren(), 3)
	local row = page.Worktrees:GetChildren()[3]
	equal(string.find(row.Text, "○ combat", 1, true) ~= nil, true, row.Text)
	drawn.click(row)
	equal(requests[1].request.checkout, "b")
	equal(page.Switch.Active, false)
	requests[1].answer(PREVIEW)
	equal(page.Switch.Active, true)
	equal(page.Paths.Visible, true)
	drawn.click(page.Paths)
	equal(string.find(page.Preview.Text, "- ReplicatedStorage", 1, true) ~= nil, true)
	drawn.click(page.Switch)
	equal(requests[2].request.method, "switch")
	requests[2].answer(nil, { code = "conflict", message = "Edited in Studio" })
	equal(page.Message.Text, "Edited in Studio")
	equal(page.Retry.Visible, true)
	equal(page.Retry.LayoutOrder < page.Worktrees.LayoutOrder, true)

	table.remove(session.worktrees)
	drawn.render(session)
	equal(#page.Worktrees:GetChildren(), 2)
	drawn.recolor()
	equal(page.BackgroundColor3.R, 1)
	equal(page.Header.TextColor3.R, 1)
end

function tests.every_source_compiles_and_the_model_contains_it()
	for _, name in fs.readDir("plugin/src") do
		luau.compile(fs.readFile(`plugin/src/{name}`))
	end
	local model = process.args[1]
	if not model then
		error("pass the path of the built plugin model")
	end
	local built = roblox.deserializeModel(fs.readFile(model))
	equal(#built, 1)
	equal(built[1].Main.ClassName, "Script")
	equal(built[1].Main.Source, fs.readFile("plugin/src/Main.server.luau"))
	for _, name in { "Host", "Session", "Tree", "View" } do
		equal(built[1][name].Source, fs.readFile(`plugin/src/{name}.luau`), name)
	end
end

local names = {}
for name in tests do
	table.insert(names, name)
end
table.sort(names)
local failed = 0
for _, name in names do
	local ok, failure = xpcall(tests[name], function(message)
		return `{message}\n{debug.traceback()}`
	end)
	print(`{if ok then "ok    " else "FAILED"} {name}`)
	if not ok then
		failed += 1
		print(failure)
	end
end
print(`{#names - failed} passed, {failed} failed`)
process.exit(if failed == 0 then 0 else 1)
