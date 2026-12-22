require "socket"

server = TCPServer.new("127.0.0.1", 4567)
puts "ruby listening on http://127.0.0.1:4567"
loop do
  client = server.accept
  begin
    client.readpartial(1024)
    client.write("HTTP/1.1 200 OK\r\nContent-Length: 16\r\n\r\nHello from Ruby\n")
  rescue EOFError, Errno::ECONNRESET, Errno::EPIPE
  ensure
    client.close
  end
end
