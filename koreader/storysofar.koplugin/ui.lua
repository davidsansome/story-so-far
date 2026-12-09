--[[
    E-ink friendly KOReader UI screens for StorySoFar.
    Uses ScrollHtmlWidget for real grayscale highlights and tappable entity links.
]]

local Blitbuffer = require("ffi/blitbuffer")
local ButtonDialog = require("ui/widget/buttondialog")
local ButtonTable = require("ui/widget/buttontable")
local CenterContainer = require("ui/widget/container/centercontainer")
local Device = require("device")
local FrameContainer = require("ui/widget/container/framecontainer")
local Geom = require("ui/geometry")
local GestureRange = require("ui/gesturerange")
local InfoMessage = require("ui/widget/infomessage")
local InputContainer = require("ui/widget/container/inputcontainer")
local InputDialog = require("ui/widget/inputdialog")
local Menu = require("ui/widget/menu")
local ScrollHtmlWidget = require("ui/widget/scrollhtmlwidget")
local Size = require("ui/size")
local TitleBar = require("ui/widget/titlebar")
local UIManager = require("ui/uimanager")
local VerticalGroup = require("ui/widget/verticalgroup")
local _ = require("gettext")

local Screen = Device.screen

local UI = {}

local DIALOG_CSS = [[
    @page { margin: 0; }
    body {
        margin: 0;
        padding: 0;
        color: #000000;
        line-height: 1.48;
    }
    p {
        margin: 0 0 0.75em 0;
    }
    a {
        color: #000000;
        text-decoration: underline;
        font-weight: bold;
    }
    .recent {
        background-color: #dcdad0;
        padding: 1px 2px;
    }
    .subtitle {
        font-size: 0.9em;
        color: #333333;
        margin-bottom: 0.25em;
    }
    .aliases {
        font-size: 0.85em;
        color: #444444;
        margin-bottom: 0.65em;
    }
    .status-box {
        border: 1px solid #222222;
        background-color: #e7e5dc;
        padding: 6px 8px;
        margin: 0.5em 0 0.85em 0;
        font-size: 0.92em;
    }
    .section-head {
        font-size: 0.85em;
        font-weight: bold;
        text-transform: uppercase;
        border-bottom: 1px solid #666666;
        padding-bottom: 3px;
        margin: 1em 0 0.6em 0;
    }
    .timeline {
        border-left: 2px solid #222222;
        padding-left: 10px;
    }
    .tl-item {
        margin-bottom: 0.7em;
    }
    .tl-ch {
        font-size: 0.82em;
        font-weight: bold;
        margin-bottom: 2px;
    }
    .tl-text {
        font-size: 0.92em;
    }
    .prior-box {
        border: 1px solid #666666;
        padding: 6px 8px;
        margin-bottom: 0.85em;
        font-size: 0.9em;
    }
]]

local function prominence_glyphs(prominence)
    if prominence == "Major" then return "✦✦✦" end
    if prominence == "Secondary" then return "✦✦✧" end
    return "✦✧✧"
end

local function html_escape(s)
    if not s then return "" end
    return (tostring(s)
        :gsub("&", "&amp;")
        :gsub("<", "&lt;")
        :gsub(">", "&gt;")
        :gsub('"', "&quot;"))
end

--- Convert [[entity_id|Label]] tags into tappable <a href="entity:entity_id">Label</a> links.
local function rich_html(raw_text)
    if not raw_text or raw_text == "" then return "" end
    if not raw_text:find("%[%[") then
        return html_escape(raw_text)
    end

    local out = {}
    local pos = 1
    while true do
        local s, e, inner = raw_text:find("%[%[([^%[%]]+)%]%]", pos)
        if not s then
            table.insert(out, html_escape(raw_text:sub(pos)))
            break
        end
        if s > pos then
            table.insert(out, html_escape(raw_text:sub(pos, s - 1)))
        end
        local pipe = inner:find("|", 1, true)
        if pipe then
            local eid = inner:sub(1, pipe - 1):match("^%s*(.-)%s*$")
            local label = inner:sub(pipe + 1):match("^%s*(.-)%s*$")
            table.insert(out, string.format('<a href="entity:%s">%s</a>', html_escape(eid), html_escape(label)))
        else
            table.insert(out, html_escape(inner))
        end
        pos = e + 1
    end
    return table.concat(out)
end

-- ---------------------------------------------------------------------------
-- Reusable E-Ink Rich HTML Dialog (TitleBar + ScrollHtmlWidget + ButtonTable)
-- ---------------------------------------------------------------------------

local HtmlDialog = InputContainer:extend{
    title = "",
    subtitle = nil,
    html_body = "",
    buttons_table = nil,
    on_entity_tap = nil,
}

function HtmlDialog:init()
    local screen_w = Screen:getWidth()
    local screen_h = Screen:getHeight()
    local width = math.floor(screen_w * 0.92)
    local height = math.floor(screen_h * 0.86)
    local padding = Size.padding.large

    self.ges_events = {
        TapClose = {
            GestureRange:new{
                ges = "tap",
                range = Geom:new{ x = 0, y = 0, w = screen_w, h = screen_h },
            },
        },
    }

    local title_bar = TitleBar:new{
        width = width,
        title = self.title,
        subtitle = self.subtitle,
        with_bottom_line = true,
        close_callback = function()
            UIManager:close(self)
        end,
        show_parent = self,
    }

    local button_table = nil
    local btn_h = 0
    if self.buttons_table and #self.buttons_table > 0 then
        button_table = ButtonTable:new{
            width = width - 2 * padding,
            buttons = self.buttons_table,
            zero_sep = true,
            show_parent = self,
        }
        btn_h = button_table:getSize().h
    end

    local content_h = height - title_bar:getHeight() - btn_h - 2 * padding
    local content_w = width - 2 * padding

    self.scroll_html = ScrollHtmlWidget:new{
        html_body = self.html_body,
        css = DIALOG_CSS,
        default_font_size = Screen:scaleBySize(21),
        width = content_w,
        height = math.max(Screen:scaleBySize(120), content_h),
        dialog = self,
        html_link_tapped_callback = function(link)
            local uri = type(link) == "table" and (link.uri or link.href or "") or tostring(link or "")
            local eid = uri:match("^entity:(.+)$")
            if eid and self.on_entity_tap then
                self.on_entity_tap(eid)
            end
        end,
    }

    local vgroup = VerticalGroup:new{ align = "center" }
    table.insert(vgroup, title_bar)
    table.insert(vgroup, FrameContainer:new{
        bordersize = 0,
        padding = padding,
        self.scroll_html,
    })
    if button_table then
        table.insert(vgroup, button_table)
    end

    self.frame = FrameContainer:new{
        radius = Size.radius.window,
        bordersize = Size.border.window,
        padding = 0,
        margin = 0,
        background = Blitbuffer.COLOR_WHITE,
        vgroup,
    }

    self[1] = CenterContainer:new{
        dimen = Screen:getSize(),
        self.frame,
    }
end

function HtmlDialog:onTapClose(_, ges)
    if self.frame and self.frame.dimen and ges.pos:notIntersectWith(self.frame.dimen) then
        UIManager:close(self)
        return true
    end
    return false
end

function HtmlDialog:onShow()
    UIManager:setDirty(self, function()
        return "ui", self.frame and self.frame.dimen
    end)
    return true
end

function HtmlDialog:onCloseWidget()
    UIManager:setDirty(nil, function()
        return "flashui", self.frame and self.frame.dimen
    end)
end

-- ---------------------------------------------------------------------------
-- Story So Far (Flowing 2-3 Paragraphs + Grayscale Highlight + Tappable Links)
-- ---------------------------------------------------------------------------

local function build_story_html(summary, recent_window)
    local chunks = {}

    if summary.prior_series_summary and summary.prior_series_summary ~= "" then
        table.insert(
            chunks,
            '<div class="prior-box"><strong>Previously in this series:</strong> ' ..
            rich_html(summary.prior_series_summary) ..
            "</div>"
        )
    end

    local beats = summary.story_beats or {}
    if #beats > 0 then
        local has_explicit_paras = false
        for _, b in ipairs(beats) do
            if (tonumber(b.paragraph) or 1) > 1 then
                has_explicit_paras = true
                break
            end
        end

        local para_groups = {}
        if has_explicit_paras then
            local last_p = nil
            for _, b in ipairs(beats) do
                local p = tonumber(b.paragraph) or 1
                if p ~= last_p then
                    table.insert(para_groups, {})
                    last_p = p
                end
                table.insert(para_groups[#para_groups], b)
            end
        else
            local per_para = math.max(2, math.ceil(#beats / 3))
            for i = 1, #beats, per_para do
                local grp = {}
                for j = i, math.min(i + per_para - 1, #beats) do
                    table.insert(grp, beats[j])
                end
                table.insert(para_groups, grp)
            end
        end

        for _, grp in ipairs(para_groups) do
            local sentences = {}
            for _, b in ipairs(grp) do
                local ch_num = tonumber(b.chapter_added) or 0
                local is_recent = recent_window > 0 and ch_num > 0 and (summary.effective_up_to - ch_num < recent_window)
                local html_txt = rich_html(b.text or "")
                if is_recent then
                    table.insert(sentences, '<span class="recent">' .. html_txt .. "</span>")
                else
                    table.insert(sentences, html_txt)
                end
            end
            table.insert(chunks, "<p>" .. table.concat(sentences, " ") .. "</p>")
        end
    elseif summary.story_so_far and summary.story_so_far ~= "" then
        for para in summary.story_so_far:gmatch("[^\n]+") do
            local trimmed = para:match("^%s*(.-)%s*$")
            if trimmed ~= "" then
                table.insert(chunks, "<p>" .. rich_html(trimmed) .. "</p>")
            end
        end
    else
        table.insert(chunks, "<p>" .. html_escape(_("No summaries available for this chapter yet.")) .. "</p>")
    end

    return table.concat(chunks, "\n")
end

function UI.showStorySoFar(plugin)
    local store = plugin:openStore()
    if not store then
        plugin:promptSyncIfMissing()
        return
    end
    local max_ch = plugin:getSpoilerChapter(store)
    local summary = store:getSummaryUpTo(max_ch)
    store:close()

    local recent_win = plugin:getRecentWindow()
    local html = build_story_html(summary, recent_win)

    local dlg
    dlg = HtmlDialog:new{
        title = _("Story So Far"),
        subtitle = string.format(_("No spoilers past: Ch %d · Highlighting last %d ch"), summary.effective_up_to, recent_win),
        html_body = html,
        on_entity_tap = function(entity_id)
            UIManager:close(dlg)
            UI.showEntityDetail(plugin, entity_id, function()
                UI.showStorySoFar(plugin)
            end)
        end,
        buttons_table = {
            {
                {
                    text = _("− Ch"),
                    callback = function()
                        UIManager:close(dlg)
                        plugin:adjustSpoilerChapter(-1)
                        UI.showStorySoFar(plugin)
                    end,
                },
                {
                    text = _("+ Ch"),
                    callback = function()
                        UIManager:close(dlg)
                        plugin:adjustSpoilerChapter(1)
                        UI.showStorySoFar(plugin)
                    end,
                },
                {
                    text = _("Recaps"),
                    callback = function()
                        UIManager:close(dlg)
                        UI.showChapterRecaps(plugin)
                    end,
                },
                {
                    text = _("Characters & Objects"),
                    callback = function()
                        UIManager:close(dlg)
                        UI.showEntitiesMenu(plugin)
                    end,
                },
            },
        },
    }
    UIManager:show(dlg)
end

-- ---------------------------------------------------------------------------
-- Chapter Recaps (Newest First + Tappable Entity Links)
-- ---------------------------------------------------------------------------

function UI.showChapterRecaps(plugin)
    local store = plugin:openStore()
    if not store then
        plugin:promptSyncIfMissing()
        return
    end
    local max_ch = plugin:getSpoilerChapter(store)
    local summary = store:getSummaryUpTo(max_ch)
    store:close()

    local items = {}
    for _, r in ipairs(summary.chapter_recaps) do
        local label = string.format("Ch %d: %s", r.story_index, r.title)
        table.insert(items, {
            text = label,
            callback = function()
                local paras = {}
                for p in (r.chapter_recap or ""):gmatch("[^\n]+") do
                    local tr = p:match("^%s*(.-)%s*$")
                    if tr ~= "" then table.insert(paras, "<p>" .. rich_html(tr) .. "</p>") end
                end
                local r_dlg
                r_dlg = HtmlDialog:new{
                    title = label,
                    html_body = table.concat(paras, "\n"),
                    on_entity_tap = function(entity_id)
                        UIManager:close(r_dlg)
                        UI.showEntityDetail(plugin, entity_id, function()
                            UI.showChapterRecaps(plugin)
                        end)
                    end,
                    buttons_table = {
                        {
                            {
                                text = _("← Recaps"),
                                callback = function() UIManager:close(r_dlg) end,
                            },
                            {
                                text = _("Story So Far"),
                                callback = function()
                                    UIManager:close(r_dlg)
                                    UI.showStorySoFar(plugin)
                                end,
                            },
                        },
                    },
                }
                UIManager:show(r_dlg)
            end,
        })
    end

    if #items == 0 then
        UIManager:show(InfoMessage:new{
            text = _("No completed chapter recaps yet for this position."),
            timeout = 3,
        })
        return
    end

    local menu = Menu:new{
        title = string.format(_("Chapter Recaps (Ch 1–%d, newest first)"), summary.effective_up_to),
        item_table = items,
        is_borderless = true,
        is_popout = false,
    }
    UIManager:show(menu)
end

-- ---------------------------------------------------------------------------
-- Entity Detail Popup (Styled Status Box, Tappable Links, Newest-First Timeline)
-- ---------------------------------------------------------------------------

function UI.showEntityDetail(plugin, entity_id, on_back)
    local store = plugin:openStore()
    if not store then return end
    local max_ch = plugin:getSpoilerChapter(store)
    local ent = store:getEntityDetailAt(entity_id, max_ch)
    store:close()

    if not ent then
        UIManager:show(InfoMessage:new{
            text = _("Character/object not yet introduced by this chapter."),
            timeout = 2,
        })
        return
    end

    local html_parts = {}
    if ent.subtype and ent.subtype ~= "" then
        table.insert(html_parts, '<div class="subtitle">' .. html_escape(ent.subtype) .. "</div>")
    end
    if ent.aliases and #ent.aliases > 0 then
        table.insert(html_parts, '<div class="aliases">aka ' .. html_escape(table.concat(ent.aliases, ", ")) .. "</div>")
    end
    if ent.current_status and ent.current_status ~= "" then
        table.insert(
            html_parts,
            '<div class="status-box"><strong>Current Status:</strong> ' .. rich_html(ent.current_status) .. "</div>"
        )
    end
    if ent.summary_so_far and ent.summary_so_far ~= "" then
        table.insert(html_parts, "<p>" .. rich_html(ent.summary_so_far) .. "</p>")
    end

    table.insert(html_parts, '<div class="section-head">Timeline So Far (Newest First)</div>')
    if ent.timeline and #ent.timeline > 0 then
        table.insert(html_parts, '<div class="timeline">')
        for _, ev in ipairs(ent.timeline) do
            table.insert(
                html_parts,
                string.format(
                    '<div class="tl-item"><div class="tl-ch">Ch %d · %s</div><div class="tl-text">%s</div></div>',
                    ev.story_index,
                    html_escape(ev.chapter_title),
                    rich_html(ev.event_text)
                )
            )
        end
        table.insert(html_parts, "</div>")
    else
        table.insert(html_parts, "<p>" .. html_escape(_("No chapter events recorded yet.")) .. "</p>")
    end

    local dlg
    local buttons = {}
    if on_back then
        table.insert(buttons, {
            text = _("← Back"),
            callback = function()
                UIManager:close(dlg)
                on_back()
            end,
        })
    end
    table.insert(buttons, {
        text = _("Characters & Objects"),
        callback = function()
            UIManager:close(dlg)
            UI.showEntitiesMenu(plugin)
        end,
    })
    table.insert(buttons, {
        text = _("Story So Far"),
        callback = function()
            UIManager:close(dlg)
            UI.showStorySoFar(plugin)
        end,
    })

    dlg = HtmlDialog:new{
        title = string.format("%s  %s", ent.canonical_name, prominence_glyphs(ent.prominence)),
        html_body = table.concat(html_parts, "\n"),
        on_entity_tap = function(target_id)
            if target_id == entity_id then return end
            UIManager:close(dlg)
            UI.showEntityDetail(plugin, target_id, function()
                UI.showEntityDetail(plugin, entity_id, on_back)
            end)
        end,
        buttons_table = { buttons },
    }
    UIManager:show(dlg)
end

-- ---------------------------------------------------------------------------
-- Characters & Objects Paginated Menu
-- ---------------------------------------------------------------------------

function UI.showEntitiesMenu(plugin, opts)
    opts = opts or {}
    local store = plugin:openStore()
    if not store then
        plugin:promptSyncIfMissing()
        return
    end
    local max_ch = plugin:getSpoilerChapter(store)
    local entities, categories, minor_count = store:getEntitiesAt(max_ch, {
        include_minor = opts.include_minor,
        category = opts.category,
        query = opts.query,
    })

    local on_page = {}
    if not opts.query and not opts.category then
        local page_text = plugin:getCurrentPageText()
        if page_text and page_text ~= "" then
            on_page = store:findEntitiesInText(page_text, max_ch)
        end
    end
    store:close()

    local items = {}

    table.insert(items, {
        text = opts.query and string.format(_("🔍 Search: \"%s\" (tap to change)"), opts.query) or _("🔍 Search by name or alias..."),
        bold = true,
        callback = function()
            local dlg
            dlg = InputDialog:new{
                title = _("Search Characters & Objects"),
                input = opts.query or "",
                buttons = {
                    {
                        {
                            text = _("Clear"),
                            callback = function()
                                UIManager:close(dlg)
                                opts.query = nil
                                UI.showEntitiesMenu(plugin, opts)
                            end,
                        },
                        {
                            text = _("Search"),
                            is_enter_default = true,
                            callback = function()
                                local q = dlg:getInputText()
                                UIManager:close(dlg)
                                opts.query = (q and q ~= "") and q or nil
                                UI.showEntitiesMenu(plugin, opts)
                            end,
                        },
                    },
                },
            }
            UIManager:show(dlg)
            dlg:onShowKeyboard()
        end,
    })

    table.insert(items, {
        text = string.format(
            _("Filter: %s  |  Minor (%d): %s"),
            opts.category or _("All Categories"),
            minor_count,
            opts.include_minor and _("Shown") or _("Hidden")
        ),
        callback = function()
            local cat_buttons = {
                {
                    {
                        text = opts.include_minor and _("Hide Minor Entities") or string.format(_("Show Minor Entities (%d)"), minor_count),
                        callback = function()
                            UIManager:close(UI._filter_dlg)
                            opts.include_minor = not opts.include_minor
                            UI.showEntitiesMenu(plugin, opts)
                        end,
                    },
                },
                {
                    {
                        text = _("All Categories"),
                        callback = function()
                            UIManager:close(UI._filter_dlg)
                            opts.category = nil
                            UI.showEntitiesMenu(plugin, opts)
                        end,
                    },
                },
            }
            for _, cat in ipairs(categories) do
                table.insert(cat_buttons, {
                    {
                        text = cat,
                        callback = function()
                            UIManager:close(UI._filter_dlg)
                            opts.category = cat
                            UI.showEntitiesMenu(plugin, opts)
                        end,
                    },
                })
            end
            UI._filter_dlg = ButtonDialog:new{
                title = _("Filter Characters & Objects"),
                buttons = cat_buttons,
            }
            UIManager:show(UI._filter_dlg)
        end,
    })

    local on_page_ids = {}
    if #on_page > 0 then
        for _, ent in ipairs(on_page) do
            on_page_ids[ent.entity_id] = true
            local sub = (ent.subtype and ent.subtype ~= "") and (" — " .. ent.subtype) or ""
            table.insert(items, {
                text = "★ " .. ent.canonical_name .. sub,
                mandatory = prominence_glyphs(ent.prominence),
                callback = function()
                    UI.showEntityDetail(plugin, ent.entity_id, function()
                        UI.showEntitiesMenu(plugin, opts)
                    end)
                end,
            })
        end
    end

    for _, ent in ipairs(entities) do
        if not on_page_ids[ent.entity_id] then
            local sub = (ent.subtype and ent.subtype ~= "") and (" — " .. ent.subtype) or ""
            table.insert(items, {
                text = ent.canonical_name .. sub,
                mandatory = prominence_glyphs(ent.prominence),
                callback = function()
                    UI.showEntityDetail(plugin, ent.entity_id, function()
                        UI.showEntitiesMenu(plugin, opts)
                    end)
                end,
            })
        end
    end

    local menu = Menu:new{
        title = string.format(_("Characters & Objects (Ch 1–%d)"), max_ch),
        item_table = items,
        is_borderless = true,
        is_popout = false,
    }
    UIManager:show(menu)
end

function UI.showMatchChooser(plugin, matches, title)
    local buttons = {}
    for _, ent in ipairs(matches) do
        local sub = (ent.subtype and ent.subtype ~= "") and (" (" .. ent.subtype .. ")") or ""
        table.insert(buttons, {
            {
                text = string.format("%s%s  %s", ent.canonical_name, sub, prominence_glyphs(ent.prominence)),
                callback = function()
                    UIManager:close(UI._match_dlg)
                    UI.showEntityDetail(plugin, ent.entity_id)
                end,
            },
        })
    end
    UI._match_dlg = ButtonDialog:new{
        title = title or _("Select Character / Object"),
        buttons = buttons,
    }
    UIManager:show(UI._match_dlg)
end

return UI
