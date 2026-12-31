local fs = require("@lune/fs")
local process = require("@lune/process")
local task = require("@lune/task")

local Session = require("../src/Session")
local Tree = require("../src/Tree")
local View = require("../src/View")
local support = require("./support")

local BASE = process.args[1]
local service = support.service(BASE)
local expect, step = support.expect, support.step
local MAIN, OTHER = service.main, `{BASE}/repo/other`
local DAMAGE = "packages/combat/out/Damage.luau"

local function window(id, pairing)
	local world = support.world()
	local host = support.host(world, { sessionId = id, connect = support.connect(service.port) })
	host.savePairing(pairing)
	local session = Session.new(host, Tree, function() end)
	local panel = View.controller(session, function() end)
	local self = { world = world, host = host, session = session, panel = panel }

	function self.until_(what, accept)
		support.until_(`{id}: {what}`, session, accept)
	end

	function self.idle()
		self.until_("the panel", function()
			return not panel.choice.busy
		end)
		if panel.choice.problem then
			error(panel.choice.problem.message, 2)
		end
	end

	function self.choose(target)
		self.until_("the choice", function()
			return session.targets ~= nil
		end)
		expect(View.describe(session, panel.choice).header, "Which target is this window?", "header")
		panel.select(target)
		self.until_("the worktrees", function()
			return #session.worktrees == 2
		end)
		self.idle()
		expect(session.status.target, target, "target")
	end

	function self.switch(label)
		for _, worktree in session.worktrees do
			if worktree.label == label then
				panel.select(worktree.id)
			end
		end
		self.idle()
		expect(View.describe(session, panel.choice).buttons.Switch.enabled, true, "Switch is enabled")
		panel.press("Switch")
		self.idle()
	end

	function self.damage(expected)
		self.until_(`Damage to be {expected}`, function()
			local combat = world.storage:FindFirstChild("Combat")
			local damage = combat and combat:FindFirstChild("Damage")
			local state = session.status and session.status.state
			return damage and damage.Source == expected and state == "verified"
		end)
	end

	task.spawn(session.run, session)
	return self
end

local ok, failure = xpcall(function()
	service.run("examples/fixture", { `{BASE}/repo`, "--places" }, process.cwd)
	service.run("rxk", { "trust" }, MAIN)
	local code = service.start()
	local lobby = window("lobby-window")
	lobby.session:pair(code)
	lobby.choose("lobby")
	local match = window("match-window", lobby.host.loadPairing())
	match.choose("match")
	step("two windows chose their targets")

	lobby.switch("main")
	match.switch("main")
	lobby.damage("return 1\n")
	match.damage("return 1\n")
	expect(lobby.world.server.Lobby.Main.ClassName, "Script", "Main")
	expect(lobby.world.server:FindFirstChild("Match"), nil, "Match in the lobby")
	expect(match.world.server:FindFirstChild("Lobby"), nil, "Lobby in the match")
	step("both places hold main")

	local note = support.instance("StringValue", "DesignerNote", lobby.world.storage)
	fs.writeFile(`{MAIN}/{DAMAGE}`, "return 2\n")
	lobby.damage("return 2\n")
	match.damage("return 2\n")
	step("one shared edit reached both")

	match.switch("other")
	match.damage("return 'other'\n")
	local writes = #lobby.world.recordings
	fs.writeFile(`{OTHER}/{DAMAGE}`, "return 'other 2'\n")
	match.damage("return 'other 2'\n")
	expect(#lobby.world.recordings, writes, "lobby writes")
	writes = #match.world.recordings
	fs.writeFile(`{MAIN}/{DAMAGE}`, "return 3\n")
	lobby.damage("return 3\n")
	task.wait(0.8)
	expect(#match.world.recordings, writes, "match writes")
	step("each window follows only its own worktree")

	service.kill()
	for _, side in { lobby, match } do
		side.until_("the disconnect", function()
			return side.session.link == "retrying"
		end)
	end
	fs.writeFile(`{MAIN}/{DAMAGE}`, "return 4\n")
	fs.writeFile(`{OTHER}/{DAMAGE}`, "return 'other 3'\n")
	service.start()
	lobby.damage("return 4\n")
	match.damage("return 'other 3'\n")
	expect(note.Parent, lobby.world.storage, "DesignerNote parent")
	step("both recovered after a killed daemon")
end, function(message)
	return `{message}\n{debug.traceback()}`
end)

if not ok then
	print(`FAILED {failure}`)
	service.finish(1)
end
print("two-place demo passed")
service.finish(0)
