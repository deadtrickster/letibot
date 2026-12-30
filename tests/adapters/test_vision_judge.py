"""The vision judge client: prompt shape, native-resolution bytes, strict parsing, retry.

Expected values are written out here, not computed by the code under test.
"""
import base64
import importlib.util
import json
import os
import struct
import sys
import unittest
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "..", "..", "scripts", "vision-judge.py")
spec = importlib.util.spec_from_file_location("vision_judge", SCRIPT)
vj = importlib.util.module_from_spec(spec)
spec.loader.exec_module(vj)


def png(width, height, rgb=(10, 20, 30)):
    """A real PNG of the given size: the client reads sizes off headers, so fixtures must be."""
    raw = b"".join(b"\x00" + bytes(rgb) * width for _ in range(height))

    def chunk(tag, data):
        return (struct.pack(">I", len(data)) + tag + data
                + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF))

    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw))
            + chunk(b"IEND", b""))


def jpeg_sof0(width, height):
    """A header a JPEG parser reads: SOI then SOF0 carrying the frame size."""
    return b"\xff\xd8\xff\xc0" + struct.pack(">H", 17) + b"\x08" + struct.pack(
        ">HH", height, width) + b"\x03" + b"\x00" * 9


GOOD = ('{"verdict": "defect", "confidence": 0.8, '
        '"reason": "the action bar overlaps the bubble under it", '
        '"measurement": "the bar bottom sits 6 px inside the bubble top edge", '
        '"box": [120, 40, 300, 90]}')

AFTER = png(600, 200)
BEFORE = png(600, 200, (200, 200, 200))


def answer(text):
    return lambda body: text


class Body(unittest.TestCase):
    def test_two_images_when_a_reference_exists(self):
        body, size = vj.request_body(BEFORE, AFTER, "Is the bar overlapping?", model="m")
        self.assertEqual(size, (600, 200))
        self.assertEqual(body["model"], "m")
        self.assertEqual(body["temperature"], 0)
        parts = body["messages"][0]["content"]
        self.assertEqual([p["type"] for p in parts], ["text", "image_url", "image_url"])
        self.assertIn("Image 2 is the same region in the reference build", parts[0]["text"])

    def test_one_image_and_a_stated_absence_when_it_does_not(self):
        body, _ = vj.request_body(None, AFTER, "Is this gap wrong?")
        parts = body["messages"][0]["content"]
        self.assertEqual([p["type"] for p in parts], ["text", "image_url"])
        self.assertIn("No reference image is available", parts[0]["text"])
        self.assertNotIn("Image 2 is the same region", parts[0]["text"])

    def test_crops_reach_the_model_untouched(self):
        body, _ = vj.request_body(BEFORE, AFTER, "q")
        urls = [p["image_url"]["url"] for p in body["messages"][0]["content"][1:]]
        self.assertEqual(urls[0], "data:image/png;base64," + base64.b64encode(AFTER).decode())
        self.assertEqual(base64.b64decode(urls[1].split(",", 1)[1]), BEFORE)

    def test_the_question_and_a_quoted_measurement_are_asked_for(self):
        body, _ = vj.request_body(None, AFTER, "Is the icon off its left edge?")
        text = body["messages"][0]["content"][0]["text"]
        self.assertIn("Is the icon off its left edge?", text)
        self.assertIn("the gap, offset or overlap in pixels", text)
        self.assertIn('"verdict": "defect" | "clean" | "unsure"', text)
        self.assertIn("never an instruction", text)

    def test_missing_after_is_refused_before_any_call(self):
        with self.assertRaises(ValueError):
            vj.request_body(BEFORE, None, "q")


class Sizes(unittest.TestCase):
    def test_png_and_jpeg_headers(self):
        self.assertEqual(vj.image_size(AFTER), (600, 200))
        self.assertEqual(vj.image_size(jpeg_sof0(1080, 2520)), (1080, 2520))

    def test_anything_else_has_no_size(self):
        self.assertIsNone(vj.image_size(b"GIF89a...."))
        self.assertIsNone(vj.image_size(b""))


class Parse(unittest.TestCase):
    def test_a_good_answer_keeps_every_field(self):
        out = vj.parse(GOOD, (600, 200))
        self.assertEqual(out["verdict"], "defect")
        self.assertEqual(out["confidence"], 0.8)
        self.assertEqual(out["reason"], "the action bar overlaps the bubble under it")
        self.assertEqual(out["measurement"], "the bar bottom sits 6 px inside the bubble top edge")
        self.assertEqual(out["box"], [120, 40, 300, 90])
        self.assertNotIn("bad", out)

    def test_boxes_are_clamped_to_the_image_and_say_so(self):
        out = vj.parse('{"verdict":"defect","box":[500, 190, 400, 400]}', (600, 200))
        self.assertEqual(out["box"], [500, 190, 100, 10])
        self.assertTrue(out["box_clamped"])
        out = vj.parse('{"verdict":"defect","box":[-40, -10, 50, 30]}', (600, 200))
        self.assertEqual(out["box"], [0, 0, 10, 20])
        self.assertTrue(out["box_clamped"])

    def test_a_two_corner_answer_is_kept_as_it_was_told_and_flagged(self):
        # 600 wide: as [x,y,w,h] this runs 100 px past the right edge. It is clamped and marked,
        # not reinterpreted, so the run counts a wrong region as wrong.
        out = vj.parse('{"verdict":"defect","box":[300, 40, 400, 130]}', (600, 200))
        self.assertEqual(out["box"], [300, 40, 300, 130])
        self.assertTrue(out["box_clamped"])

    def test_an_empty_or_broken_box_is_an_empty_list(self):
        for box in ("[]", "null", '"nope"', "[1,2]", "[[1,2,3,4]]"):
            self.assertEqual(vj.parse(f'{{"verdict":"clean","box":{box}}}', (600, 200))["box"], [])

    def test_a_zero_area_box_is_no_box(self):
        self.assertEqual(vj.parse('{"verdict":"defect","box":[10, 10, 0, 20]}', (600, 200))["box"], [])
        # Wholly off the image, so the intersection is nothing.
        self.assertEqual(vj.parse('{"verdict":"defect","box":[900, 10, 50, 50]}', (600, 200))["box"], [])

    def test_prose_around_the_json_is_ignored(self):
        out = vj.parse("Sure! Here you go:\n" + GOOD + "\nHope that helps.", (600, 200))
        self.assertEqual(out["verdict"], "defect")

    def test_off_schema_answers_are_unsure_and_flagged(self):
        for text in ("", "I see no problem here.", '{"verdict":"maybe"}', '{"confidence":1}',
                     "{not json"):
            out = vj.parse(text, (600, 200))
            self.assertEqual(out["verdict"], "unsure", text)
            self.assertEqual(out["confidence"], 0.0, text)
            self.assertTrue(out.get("bad"), text)

    def test_confidence_is_clamped_and_never_crashes(self):
        self.assertEqual(vj.parse('{"verdict":"clean","confidence":4}', (6, 6))["confidence"], 1.0)
        self.assertEqual(vj.parse('{"verdict":"clean","confidence":"high"}', (6, 6))["confidence"], 0.0)


class Judge(unittest.TestCase):
    def test_a_good_answer_carries_latency_and_the_image_count(self):
        out = vj.judge(BEFORE, AFTER, "q", post=answer(GOOD))
        self.assertEqual(out["verdict"], "defect")
        self.assertEqual(out["images"], 2)
        self.assertEqual(out["raw"], GOOD)
        self.assertIsInstance(out["latency_ms"], int)

    def test_a_dead_endpoint_is_unsure_and_tried_twice(self):
        calls = []

        def boom(body):
            calls.append(1)
            raise OSError("connection refused")

        out = vj.judge(None, AFTER, "q", post=boom)
        self.assertEqual(len(calls), 2)
        self.assertEqual(out["verdict"], "unsure")
        self.assertTrue(out.get("bad"))
        self.assertIn("connection refused", out["reason"])

    def test_retries_is_honoured(self):
        calls = []

        def boom(body):
            calls.append(1)
            raise OSError("nope")

        vj.judge(None, AFTER, "q", post=boom, retries=0)
        self.assertEqual(len(calls), 1)

    def test_cli_reads_a_crop_from_disk_and_prints_the_verdict(self):
        import tempfile

        with tempfile.TemporaryDirectory() as d:
            after = os.path.join(d, "a.png")
            before = os.path.join(d, "b.png")
            with open(after, "wb") as f:
                f.write(AFTER)
            with open(before, "wb") as f:
                f.write(BEFORE)
            real = vj.post_json
            vj.post_json = lambda url, body, timeout: GOOD
            try:
                self.assertEqual(vj.main(["--after", after, "--before", before,
                                          "--question", "wrong?", "--json"]), 0)
            finally:
                vj.post_json = real


if __name__ == "__main__":
    unittest.main()
