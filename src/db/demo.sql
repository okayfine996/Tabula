PRAGMA foreign_keys = ON;
BEGIN;
CREATE TABLE categories (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);
CREATE TABLE customers (
    id INTEGER PRIMARY KEY, name TEXT NOT NULL, city TEXT, email TEXT UNIQUE,
    joined_at DATE NOT NULL, notes TEXT
);
CREATE TABLE products (
    id INTEGER PRIMARY KEY, name TEXT NOT NULL, category_id INTEGER REFERENCES categories(id),
    price DECIMAL(10,2) NOT NULL, stock INTEGER DEFAULT 0
);
CREATE TABLE orders (
    id INTEGER PRIMARY KEY, customer_id INTEGER NOT NULL REFERENCES customers(id),
    product_id INTEGER NOT NULL REFERENCES products(id), amount DECIMAL(10,2) NOT NULL,
    status TEXT NOT NULL DEFAULT '待付款', ordered_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE payments (
    id INTEGER PRIMARY KEY, order_id INTEGER NOT NULL REFERENCES orders(id),
    method TEXT NOT NULL, amount DECIMAL(10,2), paid_at DATETIME
);
CREATE TABLE shipments (
    id INTEGER PRIMARY KEY, order_id INTEGER NOT NULL REFERENCES orders(id),
    tracking_no TEXT, shipped_at DATETIME
);
CREATE TABLE reviews (
    id INTEGER PRIMARY KEY, product_id INTEGER NOT NULL REFERENCES products(id),
    customer_id INTEGER NOT NULL REFERENCES customers(id), rating INTEGER, content TEXT
);
CREATE TABLE inventory_log (
    id INTEGER PRIMARY KEY, product_id INTEGER NOT NULL REFERENCES products(id),
    quantity INTEGER NOT NULL, recorded_at DATETIME DEFAULT CURRENT_TIMESTAMP
);

INSERT INTO categories(name) VALUES ('照明'), ('文具'), ('桌面配件'), ('数码');
INSERT INTO customers(name,city,email,joined_at,notes) VALUES
('周亦然','杭州','yiran@example.org','2025-08-19',NULL),
('沈清和','上海','qinghe@example.org','2025-10-02','{"member":"gold","language":"zh"}'),
('陈若溪','深圳','ruoxi@example.org','2026-05-13',''),
('林墨','广州','mo@example.org','2025-09-14',NULL),
('陆知行','南京','zhixing@example.org','2025-11-24','仅工作日收货'),
('王子谦','重庆','ziqian@example.org','2026-04-07',NULL),
('叶芷晴','香港','zhiqing@example.org','2026-01-25',NULL),
('张晓雨','北京','xiaoyu@example.org','2025-04-11',NULL),
('徐瑾','苏州','jin@example.org','2026-05-05','{"member":"silver","language":"en"}'),
('唐悦','成都','yue@example.org','2026-07-24',NULL),
('吴悠','宁波','you@example.org','2026-03-17',NULL),
('梁嘉文','厦门','jiawen@example.org','2025-09-08',NULL),
('顾远','武汉','yuan@example.org','2026-02-04',NULL);
INSERT INTO products(name,category_id,price,stock) VALUES
('铝合金支架',3,169.00,84), ('黄铜签字笔',2,128.50,65), ('桌面收纳架',3,229.00,39),
('机械键盘 K3',4,579.00,23), ('磨砂台灯',1,369.00,31), ('无线充电座',4,179.00,95),
('胡桃木托盘',3,119.00,37), ('羊毛毡桌垫',3,149.50,60), ('降噪耳机',4,1299.00,45),
('旅行手账',2,78.00,26), ('便携阅读灯',1,219.00,32), ('扩展坞 Pro',4,429.00,19),
('静音鼠标',4,249.00,70), ('磁吸理线器',3,48.00,248), ('显示器挂灯',1,329.90,29),
('便携音箱',4,499.00,65), ('皮面笔记本',2,109.00,83);
WITH RECURSIVE seq(n) AS (SELECT 0 UNION ALL SELECT n+1 FROM seq WHERE n < 424)
INSERT INTO orders(id, customer_id, product_id, amount, status, ordered_at)
SELECT 10425-n, 1+(n*5+1)%13, p.id, p.price * (1 + (n%11=8)),
       CASE n%9 WHEN 0 THEN '已付款' WHEN 1 THEN '已发货' WHEN 2 THEN '已完成'
            WHEN 3 THEN '待付款' WHEN 4 THEN '已完成' WHEN 5 THEN '已退款'
            WHEN 6 THEN '已发货' WHEN 7 THEN '已付款' ELSE '已完成' END,
       datetime('2026-12-11 16:42:08', '-' || (n*2113+(n*879)%1507) || ' seconds')
FROM seq JOIN products p ON p.id = 1+(n*9+3)%17;
INSERT INTO payments(order_id,method,amount,paid_at)
SELECT id,CASE id%3 WHEN 0 THEN '微信支付' WHEN 1 THEN '支付宝' ELSE '银行卡' END,
       amount,datetime(ordered_at,'+1 minute') FROM orders WHERE status <> '待付款' AND id < 10425;
INSERT INTO shipments(order_id,tracking_no,shipped_at)
SELECT id,'SF'|| (9201958320+id),datetime(ordered_at,'+2 hours') FROM orders WHERE status IN ('已发货','已完成');
INSERT INTO reviews(product_id,customer_id,rating,content)
SELECT product_id,customer_id,4+id%2,NULL FROM orders WHERE status = '已完成' AND id%5 = 1;
INSERT INTO inventory_log(product_id,quantity,recorded_at)
SELECT product_id,-1,ordered_at FROM orders WHERE status IN ('已发货','已完成');
CREATE INDEX idx_orders_customer ON orders(customer_id);
CREATE INDEX idx_orders_time ON orders(ordered_at);
CREATE INDEX idx_products_category ON products(category_id);
CREATE VIEW order_details AS
SELECT o.id, c.name AS customer, p.name AS product, o.amount, o.status, o.ordered_at
FROM orders o JOIN customers c ON c.id = o.customer_id JOIN products p ON p.id = o.product_id;
CREATE VIEW sales_by_city AS
SELECT c.city, count(*) AS orders, round(sum(o.amount), 2) AS revenue
FROM customers c JOIN orders o ON o.customer_id = c.id
WHERE o.status IN ('已付款','已发货','已完成') GROUP BY c.city;
COMMIT;
