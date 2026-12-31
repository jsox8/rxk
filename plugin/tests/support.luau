local fs = require("@lune/fs")
local net = require("@lune/net")
local process = require("@lune/process")
local roblox = require("@lune/roblox")
local serde = require("@lune/serde")
local task = require("@lune/task")

local support = {}

function support.hash(text)
	return serde.hash("blake3", text)
end

function support.encode(value)
	return (string.gsub(serde.encode("json", value), ":{}", ":[]"))
end

function support.decode(text)
	return serde.decode("json", text)
end

function support.instance(class, name, parent, source)
	local instance = roblox.Instance.new(class)
	instance.Name = name
	if source then
		instance.Source = source
	end
	instance.Parent = parent
	return instance
end

function support.world()
	local place = roblox.Instance.new("DataModel")
	local storage = place:GetService("ReplicatedStorage")
	local server = place:GetService("ServerScriptService")
	local root = support.instance("Folder", "RxkDemo", storage)
	local recordings = {}
	local editor = {
		hash = support.hash,
		service = function(name)
			return place:FindService(name)
		end,
		create = function(class, runContext)
			local instance = roblox.Instance.new(class)
			if runContext ~= "" then
				instance.RunContext = roblox.Enum.RunContext[runContext]
			end
			return instance
		end,
		setSource = function(instance, source)
			instance.Source = source
		end,
		getSource = function(instance)
			return instance.Source
		end,
		updateSource = function(instance, callback)
			local source = callback(instance.Source)
			if source then
				instance.Source = source
			end
		end,
		beginRecording = function(label)
			table.insert(recordings, { label = label })
			return tostring(#recordings)
		end,
		finishRecording = function(id, commit)
			recordings[tonumber(id)].commit = commit
		end,
	}
	return { storage = storage, server = server, root = root, editor = editor, recordings = recordings }
end

function support.expect(actual, expected, what)
	if actual ~= expected then
		error(`{what}: expected {tostring(expected)}, got {tostring(actual)}`, 2)
	end
end

local started = os.clock()
function support.step(name)
	print(string.format("%6.2fs  %s", os.clock() - started, name))
end

function support.until_(what, session, accept)
	local deadline = os.clock() + 15
	while not accept() do
		if os.clock() > deadline then
			error(`timed out waiting for {what}: {support.encode(session.status or {})}`, 2)
		end
		task.wait(0.01)
	end
end

function support.service(base)
	if not base or fs.isDir(base) then
		error("pass a directory that does not exist yet")
	end
	local bin = `{process.cwd}target/debug`
	local port = tostring(math.random(41000, 46999))
	local env = { RXK_HOME = `{base}/home`, RXK_PORT = port }
	local service = { port = port, main = `{base}/repo/main` }
	local daemon

	function service.run(program, arguments, cwd)
		local result = process.exec(`{bin}/{program}`, arguments, { cwd = cwd, env = env })
		if not result.ok then
			error(`{program} {table.concat(arguments, " ")}: {result.stdout}{result.stderr}`, 2)
		end
		return result.stdout
	end

	function service.start()
		daemon = process.create(`{bin}/rxk`, { "dev" }, { cwd = service.main, env = env })
		local output = ""
		while true do
			output ..= daemon.stdout:read() or error(`rxk dev stopped: {daemon.stderr:readToEnd()}`)
			local code = string.match(output, "pairing code (%w+)")
			if code then
				return code
			end
		end
	end

	function service.kill()
		daemon:kill()
	end

	function service.finish(code)
		pcall(function()
			daemon:kill()
			daemon:status()
		end)
		process.exit(code)
	end

	return service
end

function support.connect(port)
	return function(onMessage, onClosed)
		local ok, socket = pcall(net.ws.connect, `ws://127.0.0.1:{port}/`)
		if not ok then
			return nil
		end
		task.spawn(function()
			while true do
				local received, text = pcall(socket.next, socket)
				if not received or not text then
					break
				end
				onMessage(text)
			end
			onClosed()
		end)
		return {
			send = function(text)
				socket:send(text)
			end,
			close = function()
				task.spawn(pcall, socket.close, socket)
			end,
		}
	end
end

function support.host(world, overrides)
	local pairing = nil
	local nonces = 0
	local host = {
		editor = world.editor,
		sessionId = "window-1",
		encode = support.encode,
		decode = support.decode,
		loadPairing = function()
			return pairing
		end,
		savePairing = function(value)
			pairing = value
		end,
		nonce = function()
			nonces += 1
			return string.format("%036d", nonces)
		end,
		random = math.random,
		clock = os.clock,
		wait = task.wait,
		spawn = task.spawn,
		placeId = function()
			return "0"
		end,
		placeName = function()
			return "Test Place"
		end,
		isEdit = function()
			return true
		end,
	}
	for name, value in overrides do
		host[name] = value
	end
	return host
end

return support
