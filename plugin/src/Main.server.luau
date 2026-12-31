--!strict

local RunService = game:GetService("RunService")

if not RunService:IsEdit() then
	return
end

local Host = require(script.Parent.Host)
local Session = require(script.Parent.Session)
local Tree = require(script.Parent.Tree)
local View = require(script.Parent.View)

local host = Host.new(plugin)
local render: ((any) -> ())? = nil
local session = Session.new(host :: any, Tree, function(current)
	if render then
		render(current)
	end
end)
render = View.mount(plugin, session)

local connections = host.observe(function()
	session:modeChanged()
end, function()
	session:studioChanged()
end)

plugin.Unloading:Connect(function()
	for _, connection in connections do
		connection:Disconnect()
	end
	session:stop()
end)

task.spawn(session.run, session)
