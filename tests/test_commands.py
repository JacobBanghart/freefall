from freefall.commands import Command, LineParser, Rejected, parse_all, parse_line


def cmd(line, **kw):
    p = parse_line(line, **kw)
    assert isinstance(p, Command), p
    return p


def test_numeric_bounds():
    for prefix in ("wait ", "click 0 0 x", "task activate ", "scroll 0 0 0 "):
        assert isinstance(parse_line(prefix + "9" * 5000), Rejected)
    assert cmd("move 2.5 3.5").args == {"x": 2, "y": 4}


def test_cut_off_quoted_text_is_rejected():
    for line in ('type "rm -rf ~/Doc', 'say "half', "type 'x", 'type "', 'done "all good', 'task add "x'):
        p = parse_line(line)
        assert isinstance(p, Rejected) and "unterminated" in p.reason, line
    assert cmd(r'type "say \"hi\""').args == {"text": 'say "hi"'}
    assert cmd("say 'it's fine'").args == {"text": "it's fine"}
    assert cmd("say don't stop").args == {"text": "don't stop"}


def test_basic_verbs():
    assert cmd("move 10 20").args == {"x": 10, "y": 20}
    assert cmd("click 5 6").args == {"x": 5, "y": 6, "button": "left", "count": 1}
    assert cmd("click 5 6 right x2").args == {"x": 5, "y": 6, "button": "right", "count": 2}
    assert cmd("double 1 2").verb == "double"
    assert cmd("drag 1 2 3 4").args == {"x1": 1, "y1": 2, "x2": 3, "y2": 4}
    assert cmd("scroll 100 200 0 300").args == {"x": 100, "y": 200, "dx": 0, "dy": 300}
    assert cmd('type "hello world"').args == {"text": "hello world"}
    assert cmd("press cmd+shift+t").args == {"keys": ["cmd", "shift", "t"]}
    assert cmd("press Enter").args == {"keys": ["return"]}
    assert cmd("hold shift").args == {"key": "shift", "modifier": True}
    assert cmd("release shift").args["key"] == "shift"
    assert cmd("wait 250").args == {"ms": 250}
    assert cmd("inspect 1 2 30 40").args == {"x": 1, "y": 2, "w": 30, "h": 40}
    assert cmd('say "on it"').args == {"text": "on it"}
    assert cmd('done "searched"').args == {"text": "searched"}
    assert cmd('note "remember"').args == {"text": "remember"}
    assert cmd('task add "buy milk"').args == {"op": "add", "text": "buy milk"}
    assert cmd("task activate 3").args == {"op": "activate", "id": 3}
    assert cmd("task done 3").args == {"op": "done", "id": 3}


def test_lenient_forms():
    assert cmd("- click 10, 20").args["x"] == 10
    assert cmd("1. click(10, 20)").args["y"] == 20
    assert cmd("`press cmd+l`").args["keys"] == ["cmd", "l"]
    assert cmd("click 10.6 20.2").args == {"x": 11, "y": 20, "button": "left", "count": 1}
    assert cmd("type “smart quotes”").args["text"] == "smart quotes"
    assert cmd('type "line\\nbreak \\"q\\""').args["text"] == 'line\nbreak "q"'
    assert cmd("press cmd + l").args["keys"] == ["cmd", "l"]
    assert cmd("hotkey cmd+t").verb == "press"
    assert cmd("doubleclick 3 4").verb == "double"


def test_prose_is_ignored():
    assert parse_line("I will open the browser now.") is None
    assert parse_line("Move the mouse to the search box") is None
    assert parse_line("Type the query into the box") is None
    assert parse_line("") is None
    assert parse_line("# comment") is None


def test_rejections():
    assert isinstance(parse_line("click 10"), Rejected)
    assert isinstance(parse_line("press cmd+notakey"), Rejected)
    assert isinstance(parse_line("wait 999999"), Rejected)
    assert isinstance(parse_line("click 2000 10", width=1280, height=800), Rejected)
    assert isinstance(parse_line("click 1 2 sideways"), Rejected)
    assert isinstance(parse_line("task activate abc"), Rejected)
    assert isinstance(parse_line('type ""'), Rejected)


def test_incremental_parser_emits_only_complete_lines():
    p = LineParser(width=1280, height=800)
    assert p.feed("click 1") == []
    assert p.feed("0 20\npre") and p.buffer == "pre"
    out = p.feed('ss return\ntype "a')
    assert [c.verb for c in out] == ["press"]
    out = p.feed('b"\n')
    assert out[0].args["text"] == "ab"
    assert p.flush() == []


def test_code_fences_and_flush():
    text = '```\nclick 1 2\npress return\n```\ndone "ok"'
    out = parse_all(text)
    assert [c.verb for c in out] == ["click", "press", "done"]
    assert [c.index for c in out] == [0, 1, 2]


def test_a_text_tool_call_reads_as_the_command_line_it_spells():
    """Sonnet 5.5 sometimes writes `<invoke>` blocks in place of command lines
    (clients/android/TICKETS.md #19)."""
    from freefall.commands import LineParser

    def run(text):
        p = LineParser(width=576, height=1280)
        return [c.raw for c in p.feed(text) + p.flush()]

    assert run(
        'Tap it.\n<invoke name="click">\n<parameter name="x">288</parameter>\n<parameter name="y">1192</parameter>\n'
    ) == ["click 288 1192"]
    assert run('<invoke name="ask">\n<parameter name="question">Turn off auto-rotate?</parameter>\n') == [
        'ask "Turn off auto-rotate?"'
    ]
    assert run('<invoke name="open"><parameter name="app">Google Play Store</parameter></invoke>') == [
        'open "Google Play Store"'
    ]
    assert run('<parameter name="press">enter</parameter>\n</invoke>') == ["press enter"]
    # Plain lines inside a block run as they are; the block adds nothing.
    assert run("<invoke>\npress enter\n</invoke>\n") == ["press enter"]
    assert run('<invoke name="scroll">\n</invoke>') == []


def test_the_command_after_a_text_tool_call():
    """What Sonnet 5.5 writes after `</invoke>` (clients/android/TICKETS.md
    #21, replayed turns): the command itself when the block was empty, the
    same command again when it was not."""
    from freefall.commands import LineParser

    def run(text, chunk=1000):
        p = LineParser(width=576, height=1280)
        out = [c for i in range(0, len(text), chunk) for c in p.feed(text[i : i + chunk])] + p.flush()
        return [c.raw for c in out], p.invokes, p.over

    for chunk in (1, 7, 1000):
        # Empty: the plain lines after it are the reply.
        assert run('Look again.\n\n<invoke name="wait">\n</invoke>\n\nwait 1500', chunk) == (["wait 1500"], 1, False)
        note = '<invoke name="note">\n</invoke>\nnote "Plan"\npress enter\n'
        assert run(note, chunk) == (['note "Plan"', "press enter"], 1, False)
        # Read: nothing after it runs, or one tap would be two.
        text = '<invoke name="press">\n<parameter name="key">enter</parameter>\n</invoke>\n\npress enter\n</parameter>\n</invoke>'
        assert run(text, chunk) == (["press enter"], 1, True)
        assert run("<invoke>\npress enter\n</invoke>\nscroll 288 900 0 600\n", chunk) == (["press enter"], 1, True)
        two = '<invoke name="press"><parameter name="key">enter</parameter></invoke><invoke name="wait"><parameter name="ms">900</parameter></invoke>'
        assert run(two, chunk) == (["press enter"], 1, True)
        # Block after empty block: the reply is over at the third.
        assert run('<invoke name="scroll">\n</invoke>\n' * 40 + "press enter\n", chunk) == ([], 3, True)


def test_more_shapes_of_text_tool_calls():
    from freefall.commands import LineParser

    def run(text):
        p = LineParser(width=576, height=1280)
        out = [c.raw for c in p.feed(text) + p.flush()]
        return out, p.unread_invoke

    assert run("<invoke>click 288 1192") == (["click 288 1192"], "")
    assert run('<invoke>\n<parameter name="name">press</parameter>\n<parameter name="key">enter</parameter>\n') == (
        ["press enter"],
        "",
    )
    assert run('I\'ll open it.\n<invoke name="press">\n') == ([], "press")
    assert run('<invoke name="wait">\n<parameter name="id">8</parameter>\n') == (["wait 8"], "")
    # An element id as a bare number is #8 (here without a table, so rejected, not the key 8).
    p = LineParser(width=576, height=1280)
    got = p.feed('<invoke name="press">\n<parameter name="id">8</parameter>\n') + p.flush()
    assert got == [] and p.unread_invoke == "press"
    assert run('<invoke>\n<parameter name="name">press</parameter>\n') == ([], "press")
