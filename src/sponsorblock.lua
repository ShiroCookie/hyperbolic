-- Hyperbolic: SponsorBlock beim Streamen in mpv.
-- mpvs ytdl_hook ruft yt-dlp auf; mit den SponsorBlock-Optionen, die Hyperbolic pro Video
-- mitgibt (ytdl-raw-options), stehen die Segmente schon in dessen JSON-Antwort.
-- sponsorblock-remove = überspringen, sponsorblock-mark = Kapitel. Braucht mpv 0.39+.
local utils = require "mp.utils"

local NAMES = {
    sponsor = "Sponsor", selfpromo = "Eigenwerbung", interaction = "Abo-/Like-Aufruf",
    intro = "Intro", outro = "Abspann", preview = "Vorschau", hook = "Aufhänger",
    filler = "Füller", music_offtopic = "Nicht-Musik",
}

local segments, last = {}, nil

-- Für die Statistik in Hyperbolic (liest über den IPC-Socket mit)
local function report(action, seg, from)
    mp.commandv("script-message", "hyperbolic-segment", mp.get_property("path", ""), action, seg.category,
        string.format("%.3f", from), string.format("%.3f", seg.stop))
end

local function set_of(list)
    local set = {}
    for name in (list or ""):gmatch("[^,]+") do set[name] = true end
    return set
end

local function clock(sec)
    return string.format("%d:%02d", math.floor(sec / 60), math.floor(sec % 60))
end

-- Markierte Segmente als Kapitel einfügen; danach geht das vorherige Kapitel weiter
local function add_chapters(marks)
    if #marks == 0 then return end
    local chapters = mp.get_property_native("chapter-list") or {}
    local function title_at(time)
        local title = "Video"
        for _, c in ipairs(chapters) do
            if c.time <= time then title = c.title or title end
        end
        return title
    end
    local out = {}
    for _, c in ipairs(chapters) do
        local inside = false
        for _, m in ipairs(marks) do
            if c.time >= m.start and c.time < m.stop then inside = true end
        end
        if not inside then out[#out + 1] = c end
    end
    if #out == 0 and marks[1].start > 1 then out[1] = { time = 0, title = "Video" } end
    local duration = mp.get_property_number("duration", math.huge)
    for _, m in ipairs(marks) do
        out[#out + 1] = { time = m.start, title = m.name }
        if m.stop < duration - 1 then out[#out + 1] = { time = m.stop, title = title_at(m.stop) } end
    end
    table.sort(out, function(a, b) return a.time < b.time end)
    mp.set_property_native("chapter-list", out)
end

mp.register_event("file-loaded", function()
    segments, last = {}, nil
    if not mp.get_property("path", ""):find("^https?://") then return end
    local raw = mp.get_property_native("ytdl-raw-options") or {}
    local skip, mark = set_of(raw["sponsorblock-remove"]), set_of(raw["sponsorblock-mark"])
    local result = mp.get_property_native("user-data/mpv/ytdl/json-subprocess-result")
    local json = result and result.stdout and utils.parse_json(result.stdout)
    local marks = {}
    for _, s in ipairs(type(json) == "table" and type(json.sponsorblock_chapters) == "table" and json.sponsorblock_chapters or {}) do
        local seg = { start = s.start_time, stop = s.end_time, category = s.category, name = NAMES[s.category] or s.category }
        if seg.start and seg.stop and seg.stop > seg.start then
            if skip[s.category] and s.type == "skip" then
                segments[#segments + 1] = seg
            elseif mark[s.category] then
                marks[#marks + 1] = seg
                if s.type == "skip" then report("mark", seg, seg.start) end
            end
        end
    end
    add_chapters(marks)
end)

mp.register_event("end-file", function() segments, last = {}, nil end)

mp.observe_property("time-pos", "number", function(_, pos)
    if not pos then return end
    local before = last
    last = pos
    for _, s in ipairs(segments) do
        -- Nur von vorn kommend überspringen: Wer absichtlich in ein Segment zurückspult, darf es sehen
        if pos >= s.start and pos < s.stop - 0.3 and (not before or before <= s.start + 0.1) then
            last = s.stop
            report("skip", s, pos)
            local duration = mp.get_property_number("duration")
            if duration and s.stop >= duration - 0.5 then
                -- Bis zum Schluss: nächstes Video bzw. Ende
                mp.commandv("seek", 100, "absolute-percent", "exact")
            else
                mp.commandv("seek", s.stop, "absolute", "exact")
            end
            mp.osd_message(string.format("Übersprungen: %s (%s)", s.name, clock(s.stop - pos)), 3)
            return
        end
    end
end)
