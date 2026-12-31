--!strict

local ChangeHistoryService = game:GetService("ChangeHistoryService")
local EncodingService = game:GetService("EncodingService")
local HttpService = game:GetService("HttpService")
local RunService = game:GetService("RunService")
local ScriptEditorService = game:GetService("ScriptEditorService")
local StudioTestService = game:GetService("StudioTestService")

local URL = "ws://127.0.0.1:47880/"
local PAIRING_SETTING = "rxkPairing"
local CONNECT_LIMIT = 5

local Host = {}

local function hash(text: string): string
	local bytes = EncodingService:ComputeStringHash(text, Enum.HashAlgorithm.Blake3)
	return (
		string.gsub(bytes, ".", function(character)
			return string.format("%02x", string.byte(character))
		end)
	)
end

local function connect(onMessage: (string) -> (), onClosed: () -> ())
	local ok, client = pcall(function()
		return HttpService:CreateWebStreamClient(Enum.WebStreamClientType.WebSocket, { Url = URL })
	end)
	if not ok then
		return nil
	end
	local thread = coroutine.running()
	local settled = false
	local opened = false
	local connections: { RBXScriptConnection } = {}

	local function settle(success: boolean)
		if not settled then
			settled = true
			opened = success
			task.spawn(thread)
		end
	end

	local function closed()
		for _, connection in connections do
			connection:Disconnect()
		end
		if opened then
			onClosed()
		else
			settle(false)
		end
	end

	table.insert(
		connections,
		client.Opened:Connect(function()
			settle(true)
		end)
	)
	table.insert(connections, client.MessageReceived:Connect(onMessage))
	table.insert(connections, client.Closed:Connect(closed))
	table.insert(connections, client.Error:Connect(closed))
	task.delay(CONNECT_LIMIT, settle, false)
	coroutine.yield()

	local function close()
		for _, connection in connections do
			connection:Disconnect()
		end
		client:Close()
	end
	if not opened then
		pcall(close)
		return nil
	end
	return {
		send = function(text: string)
			client:Send(text)
		end,
		close = close,
	}
end

function Host.new(plugin: Plugin)
	return {
		editor = {
			hash = hash,
			service = function(name: string): Instance?
				return game:FindService(name)
			end,
			create = function(class: string, runContext: string): Instance
				local instance = Instance.new(class :: any)
				if runContext ~= "" then
					(instance :: any).RunContext = (Enum.RunContext :: any)[runContext]
				end
				return instance
			end,
			setSource = function(instance: Instance, source: string)
				(instance :: any).Source = source
			end,
			getSource = function(instance: Instance): string
				return ScriptEditorService:GetEditorSource(instance :: LuaSourceContainer)
			end,
			updateSource = function(instance: Instance, callback: (string) -> string?)
				ScriptEditorService:UpdateSourceAsync(instance :: LuaSourceContainer, callback :: any)
			end,
			beginRecording = function(label: string): string?
				return ChangeHistoryService:TryBeginRecording(label, label)
			end,
			finishRecording = function(recording: string, commit: boolean)
				ChangeHistoryService:FinishRecording(
					recording,
					if commit
						then Enum.FinishRecordingOperation.Commit
						else Enum.FinishRecordingOperation.Cancel
				)
			end,
		},
		sessionId = HttpService:GenerateGUID(false),
		connect = connect,
		encode = function(value: any): string
			return HttpService:JSONEncode(value)
		end,
		decode = function(text: string): any
			return HttpService:JSONDecode(text)
		end,
		loadPairing = function(): any
			return plugin:GetSetting(PAIRING_SETTING)
		end,
		savePairing = function(pairing: any)
			plugin:SetSetting(PAIRING_SETTING, pairing)
		end,
		nonce = function(): string
			return HttpService:GenerateGUID(false)
		end,
		random = math.random,
		clock = os.clock,
		wait = function(seconds: number)
			task.wait(seconds)
		end,
		spawn = task.spawn,
		placeId = function(): string
			return tostring(game.PlaceId)
		end,
		placeName = function(): string
			return game.Name
		end,
		isEdit = function(): boolean
			return RunService:IsEdit() and StudioTestService.EditModeActive
		end,
		observe = function(onMode: () -> (), onHistory: () -> ()): { RBXScriptConnection }
			return {
				StudioTestService:GetPropertyChangedSignal("EditModeActive"):Connect(onMode),
				game:GetPropertyChangedSignal("PlaceId"):Connect(onMode),
				ChangeHistoryService.OnUndo:Connect(onHistory),
				ChangeHistoryService.OnRedo:Connect(onHistory),
			}
		end,
	}
end

return Host
