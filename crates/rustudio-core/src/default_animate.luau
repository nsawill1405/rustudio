-- Classic character controller for runs without installed avatar content.
-- Select from the live Animation children so avatar packages and edits apply.
local humanoid = script.Parent:FindFirstChildOfClass("Humanoid")
if not humanoid then return end
local animator = humanoid:FindFirstChildOfClass("Animator") or Instance.new("Animator", humanoid)
local random = Random.new()
local function choose(name)
    local slot = script:FindFirstChild(name)
    if not slot then return end
    local chosen, total = nil, 0
    for _, clip in slot:GetChildren() do
        if clip:IsA("Animation") then
            local weight = clip:FindFirstChild("Weight")
            local amount = if weight then weight.Value else 1
            if amount > 0 then
                total += amount
                if not chosen or random:NextNumber() * total < amount then chosen = clip end
            end
        end
    end
    return chosen
end

local active, current, emote
local function stop()
    local previous = active
    active, current, emote = nil, nil, nil
    if previous then previous:Stop() end
end
local function play(name)
    if current == name and not emote then return end
    stop()
    local clip = name and choose(name)
    if not clip then return end
    active = animator:LoadAnimation(clip)
    active.Priority = Enum.AnimationPriority.Core
    active.Looped = name ~= "jump"
    active:Play()
    current = name
end

local state = Enum.HumanoidStateType
local poses = {
    [state.Jumping] = "jump", [state.Freefall] = "fall",
    [state.Climbing] = "climb", [state.Seated] = "sit",
}
local function update()
    local now = humanoid:GetState()
    local moving = humanoid.MoveDirection.Magnitude > 0
    if now == state.Running or now == state.Landed then
        if not moving and emote then return end
        play(if moving then "walk" else "idle")
    elseif now == state.Swimming then
        play(if moving then "swim" else "swimidle")
    else
        play(poses[now])
    end
end
script.PlayEmote.OnInvoke = function(action)
    local clip = if type(action) == "string" then choose(action) else action
    if typeof(clip) ~= "Instance" or not clip:IsA("Animation") or current ~= "idle" then return false end
    stop()
    local track = animator:LoadAnimation(clip)
    active, emote = track, track
    track.Stopped:Once(function()
        if emote == track then
            active, emote = nil, nil
            update()
        end
    end)
    track:Play()
    return true, track
end
humanoid.StateChanged:Connect(update)
humanoid.Running:Connect(function(speed)
    if speed > 0 and humanoid:GetState() == state.Running then
        play(if speed >= humanoid.WalkSpeed then "run" else "walk")
    else
        update()
    end
end)
humanoid.Died:Connect(stop)
script.Destroying:Connect(stop)
update()
