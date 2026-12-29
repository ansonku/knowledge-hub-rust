"""像瀏覽器一樣保存 cookie、填 CSRF 的小工具。"""
import http.client
import urllib.parse


class Answer:
    def __init__(self, response):
        self.status = response.status
        self.headers = response.headers
        self.raw = response.read()
        self.text = self.raw.decode(errors="replace")
        self.location = response.headers.get("Location")
        self.set_cookies = response.headers.get_all("Set-Cookie") or []


class Browser:
    def __init__(self, base, address="192.0.2.1"):
        self.url, self.cookies, self.address = urllib.parse.urlsplit(base), {}, address

    def ask(self, method, path, body=None, headers=None):
        connection = http.client.HTTPConnection(self.url.hostname, self.url.port, timeout=30)
        headers = {"Host": "localhost:18080", "X-Hub-Client-IP": self.address, "User-Agent": "contract-tests", **(headers or {})}
        if self.cookies:
            headers["Cookie"] = "; ".join(f"{name}={value}" for name, value in self.cookies.items())
        try:
            connection.request(method, path, body.encode("utf-8", "surrogatepass") if isinstance(body, str) else body, headers)
            answer = Answer(connection.getresponse())
        finally:
            connection.close()
        for cookie in answer.set_cookies:
            name, value = cookie.split(";")[0].split("=", 1)
            if "max-age=0" in cookie.lower():
                self.cookies.pop(name, None)
            else:
                self.cookies[name] = value
        return answer

    def get(self, path, **headers):
        return self.ask("GET", path, headers=headers)

    def form(self, path, **fields):
        body = urllib.parse.urlencode({"csrfmiddlewaretoken": self.cookies.get("csrftoken", ""), **fields})
        return self.ask("POST", path, body, {"Content-Type": "application/x-www-form-urlencoded"})

    def json(self, method, path, body):
        return self.ask(method, path, body, {"Content-Type": "application/json", "X-CSRFToken": self.cookies.get("csrftoken", "")})
