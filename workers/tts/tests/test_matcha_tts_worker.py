import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

import matcha_tts_worker as worker  # noqa: E402  (sherpa_onnx is imported lazily)


def request(model_dir, **overrides):
    body = {
        'contract_version': 1,
        'text': '出门时别忘了带伞。',
        'speed': 1.0,
        'model_dir': model_dir,
        'output_path': os.path.join(model_dir, 'out.wav'),
    }
    body.update(overrides)
    return json.dumps(body, ensure_ascii=False).encode('utf-8')


class ParseRequestTest(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp()
        for name in worker.MODEL_FILES:
            open(os.path.join(self.dir, name), 'w').close()

    def test_valid_request_clamps_speed(self):
        req = worker.parse_request(request(self.dir, speed=9))
        self.assertEqual(req['speed'], 2.0)
        self.assertEqual(req['text'], '出门时别忘了带伞。')

    def test_missing_model_files_are_named(self):
        os.remove(os.path.join(self.dir, 'tokens.txt'))
        with self.assertRaises(worker.WorkerError) as caught:
            worker.parse_request(request(self.dir))
        self.assertEqual(caught.exception.code, 'invalid_input')
        self.assertIn('tokens.txt', caught.exception.message)

    def test_empty_text_and_relative_output_are_rejected(self):
        for overrides in ({'text': '  '}, {'output_path': 'out.wav'}, {'contract_version': 2}):
            with self.assertRaises(worker.WorkerError):
                worker.parse_request(request(self.dir, **overrides))


if __name__ == '__main__':
    unittest.main()
