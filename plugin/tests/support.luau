local net = require("@lune/net")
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
	local root = support.instance("Folder", "RxkDemo", storage)
	local recordings = {}
	local editor = {
		hash = support.hash,
		service = function(name)
			return place:FindService(name)
		end,
		create = function(class)
			return roblox.Instance.new(class)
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
	return { storage = storage, root = root, editor = editor, recordings = recordings }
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
