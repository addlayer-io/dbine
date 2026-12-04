-- source: crates/drivers/sqlserver/tests/backup.rs
-- line 68
CREATE DATABASE [FMT_src]
GO
-- line 71
CREATE TABLE [FMT_src].dbo.t (id int PRIMARY KEY); INSERT INTO [FMT_src].dbo.t VALUES (1), (2);
GO
-- line 89
INSERT INTO [FMT_src].dbo.t VALUES (3);
GO
-- line 172
ALTER DATABASE [FMT_x] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE []]];
GO

-- source: crates/drivers/sqlserver/tests/catalog_blocking.rs
-- line 56
CREATE DATABASE [dbine_test_catalog_blocking]
GO
-- line 61
CREATE TABLE dbo.orders (id int PRIMARY KEY, total decimal(10,2))
GO
-- line 62
CREATE TABLE dbo.child (id int)
GO
-- line 63
CREATE PROCEDURE dbo.p1 AS SELECT 1
GO
-- line 64
CREATE PROCEDURE dbo.p3 AS SELECT 3
GO
-- line 65
CREATE SEQUENCE dbo.s1
GO
-- line 66
CREATE SEQUENCE dbo.s2
GO
-- line 67
CREATE SYNONYM dbo.o1 FOR dbo.orders
GO

-- source: crates/drivers/sqlserver/tests/clone.rs
-- line 88
ALTER DATABASE CURRENT SET RECOVERY SIMPLE
GO
DECLARE @dir nvarchar(4000) = (SELECT TOP 1 LEFT(physical_name, LEN(physical_name) - CHARINDEX('/', REVERSE(physical_name)) + 1) FROM sys.database_files WHERE type = 0);
DECLARE @sql nvarchar(max) = N'ALTER DATABASE CURRENT ADD FILEGROUP FG_A;
ALTER DATABASE CURRENT ADD FILE (NAME = N''clone_fga'', FILENAME = N''' + @dir + N'dbine_clone_src_fga.ndf'', SIZE = 8MB) TO FILEGROUP FG_A;
ALTER DATABASE CURRENT ADD FILEGROUP FG_MEM CONTAINS MEMORY_OPTIMIZED_DATA;
ALTER DATABASE CURRENT ADD FILE (NAME = N''clone_mem'', FILENAME = N''' + @dir + N'dbine_clone_src_mem'') TO FILEGROUP FG_MEM;';
EXEC (@sql);
GO
CREATE SCHEMA ven
GO
CREATE SCHEMA hist
GO
CREATE XML SCHEMA COLLECTION ven.OrderSchema AS N'<xsd:schema xmlns:xsd="http://www.w3.org/2001/XMLSchema"><xsd:element name="order" type="xsd:string"/></xsd:schema>'
GO
CREATE TYPE ven.Code FROM varchar(20) NOT NULL
GO
CREATE TYPE ven.Lines AS TABLE (Id int PRIMARY KEY, Qty int CHECK (Qty > 0), Note nvarchar(10) DEFAULT N'x', INDEX IX_Qty (Qty))
GO
CREATE SEQUENCE ven.Seq AS bigint START WITH 100 INCREMENT BY 5 CACHE 20
GO
CREATE SEQUENCE ven.Unused AS int START WITH 7 INCREMENT BY 1 MINVALUE 1 MAXVALUE 1000 CYCLE NO CACHE
GO
DECLARE @x bigint = NEXT VALUE FOR ven.Seq; SET @x = NEXT VALUE FOR ven.Seq; SET @x = NEXT VALUE FOR ven.Seq;
GO
CREATE PARTITION FUNCTION pf_region (int) AS RANGE RIGHT FOR VALUES (100, 200)
GO
CREATE PARTITION SCHEME ps_region AS PARTITION pf_region TO (FG_A, [PRIMARY], FG_A)
GO
ALTER PARTITION SCHEME ps_region NEXT USED [PRIMARY]
GO
CREATE PARTITION FUNCTION pf_day (date) AS RANGE LEFT FOR VALUES ('2024-01-01', '2025-01-01')
GO
CREATE PARTITION SCHEME ps_day AS PARTITION pf_day ALL TO ([PRIMARY])
GO
CREATE FUNCTION ven.fn_double (@x int) RETURNS int WITH SCHEMABINDING AS BEGIN RETURN @x * 2 END
GO
CREATE FUNCTION ven.fn_positive (@x money) RETURNS bit AS BEGIN RETURN CASE WHEN @x >= 0 THEN 1 ELSE 0 END END
GO
CREATE TABLE ven.Customer (
    Id int IDENTITY(1000, 5) NOT NULL,
    Code ven.Code,
    Name nvarchar(100) COLLATE Latin1_General_CS_AS NOT NULL CONSTRAINT DF_Customer_Name DEFAULT N'?',
    Twice AS ven.fn_double(Id) PERSISTED,
    Rg uniqueidentifier ROWGUIDCOL NOT NULL CONSTRAINT DF_Customer_Rg DEFAULT NEWSEQUENTIALID(),
    Sp int SPARSE NULL,
    Doc xml(CONTENT ven.OrderSchema) NULL,
    Email varchar(100) MASKED WITH (FUNCTION = 'email()') NULL,
    Notes nvarchar(max) NULL,
    NextNo bigint NOT NULL CONSTRAINT DF_Customer_NextNo DEFAULT (NEXT VALUE FOR ven.Seq),
    CONSTRAINT PK_Customer PRIMARY KEY NONCLUSTERED (Id DESC) WITH (FILLFACTOR = 90) ON FG_A
) ON FG_A TEXTIMAGE_ON FG_A
GO
CREATE CLUSTERED INDEX CIX_Customer_Code ON ven.Customer (Code) ON FG_A
GO
CREATE NONCLUSTERED INDEX IX_Customer_Name ON ven.Customer (Name ASC, Code DESC) INCLUDE (Email) WHERE Email IS NOT NULL
    WITH (PAD_INDEX = ON, FILLFACTOR = 80, ALLOW_PAGE_LOCKS = OFF, STATISTICS_NORECOMPUTE = ON) ON [PRIMARY]
GO
ALTER TABLE ven.Customer ADD CONSTRAINT UQ_Customer_Rg UNIQUE NONCLUSTERED (Rg) WITH (IGNORE_DUP_KEY = OFF, ALLOW_ROW_LOCKS = OFF)
GO
CREATE INDEX IX_Customer_Disabled ON ven.Customer (Twice)
GO
ALTER INDEX IX_Customer_Disabled ON ven.Customer DISABLE
GO
CREATE STATISTICS ST_Customer_NameCode ON ven.Customer (Name, Code) WHERE Code > 'B' WITH NORECOMPUTE
GO
INSERT INTO ven.Customer (Code, Name, Sp, Doc, Email, Notes)
SELECT 'C' + RIGHT('000' + CAST(n AS varchar(3)), 3), N'Cliente ' + CAST(n AS nvarchar(10)), CASE WHEN n % 3 = 0 THEN n END,
       N'<order>x</order>', 'c' + CAST(n AS varchar(10)) + '@ejemplo.com', REPLICATE(N'n', n)
  FROM (SELECT TOP 50 ROW_NUMBER() OVER (ORDER BY (SELECT 1)) AS n FROM sys.all_objects) x
GO
CREATE TABLE ven.OrderHeader (
    Id int NOT NULL,
    Region int NOT NULL,
    Day date NOT NULL,
    Amount money NOT NULL,
    -- LOB on a partitioned table: its LOB data space is the scheme, not a filegroup.
    Remarks nvarchar(max) NULL,
    CONSTRAINT PK_OrderHeader PRIMARY KEY CLUSTERED (Id, Region)
        WITH (DATA_COMPRESSION = PAGE ON PARTITIONS (1), DATA_COMPRESSION = ROW ON PARTITIONS (2 TO 3)) ON ps_region (Region)
) ON ps_region (Region)
GO
CREATE INDEX IX_OrderHeader_Day ON ven.OrderHeader (Day) ON ps_day (Day)
GO
INSERT INTO ven.OrderHeader (Id, Region, Day, Amount, Remarks) SELECT n, (n % 3) * 100, DATEADD(day, n * 20, '2023-06-01'), n * 10, REPLICATE(N'r', n) FROM (SELECT TOP 60 ROW_NUMBER() OVER (ORDER BY (SELECT 1)) AS n FROM sys.all_objects) x
GO
ALTER TABLE ven.OrderHeader ADD CONSTRAINT CK_OrderHeader_Amount CHECK (ven.fn_positive(Amount) = 1)
GO
ALTER TABLE ven.OrderHeader WITH NOCHECK ADD CONSTRAINT CK_OrderHeader_Day CHECK (Day > '2000-01-01')
GO
ALTER TABLE ven.OrderHeader ADD CONSTRAINT CK_OrderHeader_Off CHECK (Amount < 1000000)
GO
ALTER TABLE ven.OrderHeader NOCHECK CONSTRAINT CK_OrderHeader_Off
GO
CREATE TABLE ven.OrderLine (
    Id bigint IDENTITY(1, 1) NOT NULL CONSTRAINT PK_OrderLine PRIMARY KEY CLUSTERED,
    OrderId int NOT NULL,
    Region int NOT NULL,
    CustomerId int NULL,
    Qty int NOT NULL,
    Body xml NULL
)
GO
INSERT INTO ven.OrderLine (OrderId, Region, CustomerId, Qty, Body)
SELECT n, (n % 3) * 100, 1000 + (n % 10) * 5, n, N'<l><q>' + CAST(n AS nvarchar(10)) + N'</q></l>' FROM (SELECT TOP 60 ROW_NUMBER() OVER (ORDER BY (SELECT 1)) AS n FROM sys.all_objects) x
GO
CREATE PRIMARY XML INDEX PXML_OrderLine_Body ON ven.OrderLine (Body)
GO
CREATE XML INDEX SXML_OrderLine_Path ON ven.OrderLine (Body) USING XML INDEX PXML_OrderLine_Body FOR PATH
GO
ALTER TABLE ven.OrderLine ADD CONSTRAINT FK_OrderLine_Header FOREIGN KEY (OrderId, Region) REFERENCES ven.OrderHeader (Id, Region) ON DELETE CASCADE
GO
ALTER TABLE ven.OrderLine WITH NOCHECK ADD CONSTRAINT FK_OrderLine_Customer FOREIGN KEY (CustomerId) REFERENCES ven.Customer (Id) ON UPDATE CASCADE
GO
ALTER TABLE ven.OrderLine ADD CONSTRAINT FK_OrderLine_Customer2 FOREIGN KEY (CustomerId) REFERENCES ven.Customer (Id) NOT FOR REPLICATION
GO
ALTER TABLE ven.OrderLine NOCHECK CONSTRAINT FK_OrderLine_Customer2
GO
CREATE TABLE ven.Fact (Day date NOT NULL, Store int NOT NULL, Qty int NOT NULL)
GO
CREATE CLUSTERED COLUMNSTORE INDEX CCI_Fact ON ven.Fact ORDER (Day, Store) WITH (COMPRESSION_DELAY = 10)
GO
INSERT INTO ven.Fact SELECT DATEADD(day, n, '2024-01-01'), n % 7, n FROM (SELECT TOP 100 ROW_NUMBER() OVER (ORDER BY (SELECT 1)) AS n FROM sys.all_objects) x
GO
CREATE TABLE ven.FactArchive (Day date NOT NULL, Qty int NOT NULL, INDEX CCI_FactArchive CLUSTERED COLUMNSTORE WITH (DATA_COMPRESSION = COLUMNSTORE_ARCHIVE))
GO
INSERT INTO ven.FactArchive VALUES ('2020-01-01', 1), ('2020-01-02', 2)
GO
CREATE TABLE ven.Stock (Id int NOT NULL CONSTRAINT PK_Stock PRIMARY KEY WITH (OPTIMIZE_FOR_SEQUENTIAL_KEY = ON), Qty int NOT NULL, Deleted bit NOT NULL)
GO
CREATE NONCLUSTERED COLUMNSTORE INDEX NCCI_Stock ON ven.Stock (Qty, Deleted) WHERE Deleted = 0
GO
INSERT INTO ven.Stock VALUES (1, 10, 0), (2, 20, 1), (3, 30, 0)
GO
CREATE INDEX IX_Stock_Qty ON ven.Stock (Qty DESC) WITH (DATA_COMPRESSION = PAGE)
GO
CREATE TABLE ven.Place (Id int NOT NULL CONSTRAINT PK_Place PRIMARY KEY CLUSTERED, Shape geometry NULL, Loc geography NULL)
GO
CREATE SPATIAL INDEX SIX_Place_Shape ON ven.Place (Shape) USING GEOMETRY_GRID
    WITH (BOUNDING_BOX = (0, 0, 500, 200.5), GRIDS = (LEVEL_1 = LOW, LEVEL_2 = MEDIUM, LEVEL_3 = HIGH, LEVEL_4 = MEDIUM), CELLS_PER_OBJECT = 32)
GO
CREATE SPATIAL INDEX SIX_Place_Loc ON ven.Place (Loc) USING GEOGRAPHY_AUTO_GRID WITH (CELLS_PER_OBJECT = 12)
GO
INSERT INTO ven.Place VALUES (1, geometry::STGeomFromText('POINT (10 20)', 0), geography::Point(-34.6, -58.4, 4326))
GO
CREATE TABLE ven.Session (
    Id int IDENTITY(1, 1) NOT NULL CONSTRAINT PK_Session PRIMARY KEY NONCLUSTERED HASH WITH (BUCKET_COUNT = 1024),
    Token nvarchar(50) NOT NULL,
    LastSeen datetime2(3) NOT NULL,
    INDEX IX_Session_Last NONCLUSTERED (LastSeen DESC),
    CONSTRAINT UQ_Session_Token UNIQUE NONCLUSTERED HASH (Token) WITH (BUCKET_COUNT = 2048)
) WITH (MEMORY_OPTIMIZED = ON, DURABILITY = SCHEMA_AND_DATA)
GO
INSERT INTO ven.Session (Token, LastSeen) VALUES (N'a', '2024-01-01'), (N'b', '2024-01-02'), (N'c', '2024-01-03')
GO
CREATE TABLE ven.Price (
    Id int NOT NULL CONSTRAINT PK_Price PRIMARY KEY,
    Amount decimal(10, 2) NOT NULL,
    ValidFrom datetime2 GENERATED ALWAYS AS ROW START HIDDEN NOT NULL,
    ValidTo datetime2 GENERATED ALWAYS AS ROW END HIDDEN NOT NULL,
    PERIOD FOR SYSTEM_TIME (ValidFrom, ValidTo)
) WITH (SYSTEM_VERSIONING = ON (HISTORY_TABLE = hist.PriceHistory, HISTORY_RETENTION_PERIOD = 6 MONTHS))
GO
INSERT INTO ven.Price (Id, Amount) VALUES (1, 10), (2, 20), (3, 30)
GO
UPDATE ven.Price SET Amount = Amount + 1 WHERE Id < 3
GO
CREATE TABLE ven.Empty (Id int IDENTITY(1, 1) NOT NULL CONSTRAINT PK_Empty PRIMARY KEY, X int NULL)
GO
INSERT INTO ven.Empty (X) VALUES (1), (2), (3)
GO
DELETE FROM ven.Empty
GO
CREATE TABLE ven.Log (Msg nvarchar(100) NULL) WITH (DATA_COMPRESSION = ROW)
GO
INSERT INTO ven.Log VALUES (N'uno'), (N'dos')
GO
SET ANSI_NULLS OFF
GO
SET QUOTED_IDENTIFIER OFF
GO
CREATE VIEW ven.vCustomer AS SELECT Id, Name, "x" AS Tag FROM ven.Customer WHERE Email <> NULL
GO
SET ANSI_NULLS ON
GO
SET QUOTED_IDENTIFIER ON
GO
CREATE FUNCTION ven.fnOrders (@region int) RETURNS TABLE AS RETURN (SELECT Id, Amount FROM ven.OrderHeader WHERE Region = @region)
GO
CREATE VIEW ven.vOrderTotals WITH SCHEMABINDING AS
SELECT Region, COUNT_BIG(*) AS N, SUM(Amount) AS Total FROM ven.OrderHeader GROUP BY Region
GO
CREATE UNIQUE CLUSTERED INDEX CIX_vOrderTotals ON ven.vOrderTotals (Region)
GO
CREATE INDEX IX_vOrderTotals_N ON ven.vOrderTotals (N)
GO
CREATE VIEW ven.vRegion100 AS SELECT * FROM ven.fnOrders(100)
GO
EXEC (N'CREATE PROCEDURE ven.pGet @id int AS
-- a line that reads just GO follows, inside a comment
/*
' + N'GO
*/
SELECT * FROM ven.vCustomer WHERE Id = @id')
GO
CREATE TRIGGER ven.trCustomer_A ON ven.Customer AFTER INSERT AS SET NOCOUNT ON
GO
CREATE TRIGGER ven.trCustomer_B ON ven.Customer AFTER INSERT, UPDATE AS SET NOCOUNT ON
GO
CREATE TRIGGER ven.trCustomer_Off ON ven.Customer AFTER DELETE AS SET NOCOUNT ON
GO
DISABLE TRIGGER ven.trCustomer_Off ON ven.Customer
GO
EXEC sp_settriggerorder @triggername = N'ven.trCustomer_B', @order = N'First', @stmttype = N'INSERT'
GO
EXEC sp_settriggerorder @triggername = N'ven.trCustomer_A', @order = N'Last', @stmttype = N'INSERT'
GO
CREATE TRIGGER ven.trRegion ON ven.vRegion100 INSTEAD OF INSERT AS SET NOCOUNT ON
GO
CREATE SYNONYM ven.Cust FOR ven.Customer
GO
EXEC sys.sp_addextendedproperty @name = N'Base', @value = N'Clon de prueba'
EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = N'Ventas', @level0type = N'SCHEMA', @level0name = N'ven'
EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = N'Clientes (sin IVA)', @level0type = N'SCHEMA', @level0name = N'ven', @level1type = N'TABLE', @level1name = N'Customer'
EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = N'Nombre', @level0type = N'SCHEMA', @level0name = N'ven', @level1type = N'TABLE', @level1name = N'Customer', @level2type = N'COLUMN', @level2name = N'Name'
EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = N'Por nombre', @level0type = N'SCHEMA', @level0name = N'ven', @level1type = N'TABLE', @level1name = N'Customer', @level2type = N'INDEX', @level2name = N'IX_Customer_Name'
EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = N'Monto positivo', @level0type = N'SCHEMA', @level0name = N'ven', @level1type = N'TABLE', @level1name = N'OrderHeader', @level2type = N'CONSTRAINT', @level2name = N'CK_OrderHeader_Amount'
EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = N'Al insertar', @level0type = N'SCHEMA', @level0name = N'ven', @level1type = N'TABLE', @level1name = N'Customer', @level2type = N'TRIGGER', @level2name = N'trCustomer_A'
EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = N'Totales', @level0type = N'SCHEMA', @level0name = N'ven', @level1type = N'VIEW', @level1name = N'vOrderTotals'
EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = N'El id', @level0type = N'SCHEMA', @level0name = N'ven', @level1type = N'PROCEDURE', @level1name = N'pGet', @level2type = N'PARAMETER', @level2name = N'@id'
EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = N'Código', @level0type = N'SCHEMA', @level0name = N'ven', @level1type = N'TYPE', @level1name = N'Code'
EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = N'Numerador', @level0type = N'SCHEMA', @level0name = N'ven', @level1type = N'SEQUENCE', @level1name = N'Seq'
DECLARE @n sql_variant = CAST(42 AS int);
EXEC sys.sp_addextendedproperty @name = N'Version', @value = @n, @level0type = N'SCHEMA', @level0name = N'ven', @level1type = N'TABLE', @level1name = N'Stock'
GO
-- line 525
CREATE DATABASE [dbine_clone_src]
GO
CREATE DATABASE [dbine_clone_dst]
GO
ALTER DATABASE [dbine_clone_dst] SET RECOVERY SIMPLE
GO
-- line 684
INSERT INTO ven.Empty (X) OUTPUT inserted.Id VALUES (9)
GO
-- line 689
INSERT INTO ven.Empty (X) OUTPUT inserted.Id VALUES (9)
GO
-- line 781
CREATE DATABASE [FMT_sdb]
GO
CREATE DATABASE [FMT_ddb]
GO
ALTER DATABASE [FMT_ddb] SET RECOVERY SIMPLE
GO
ALTER DATABASE [FMT_sdb] SET RECOVERY SIMPLE
GO
-- line 887
CREATE SCHEMA [sch ]]é'x]
GO
CREATE SEQUENCE [sch ]]é'x].[Seq]]ç'] AS int START WITH 3 INCREMENT BY 1 MINVALUE 1 MAXVALUE 5 CYCLE NO CACHE
GO
DECLARE @i int = 0, @x int; WHILE @i < 7 BEGIN SET @x = NEXT VALUE FOR [sch ]]é'x].[Seq]]ç']; SET @i += 1; END
GO
CREATE TABLE [sch ]]é'x].[Pár]]ent 'P'] (
  [I d]] ñ] int NOT NULL CONSTRAINT [PK ]]p'] PRIMARY KEY,
  [Có'de] nvarchar(20) NULL,
  [Del]] ] bit NOT NULL CONSTRAINT [DF ]]d'] DEFAULT 0
)
GO
CREATE UNIQUE INDEX [UX ]]code' filt] ON [sch ]]é'x].[Pár]]ent 'P'] ([Có'de]) WHERE [Có'de] IS NOT NULL AND [Del]] ] = 0
GO
INSERT INTO [sch ]]é'x].[Pár]]ent 'P'] VALUES (1, N'a', 0), (2, NULL, 0), (3, NULL, 1), (4, N'a', 1)
GO
CREATE TABLE [sch ]]é'x].[Chi]]ld 'C'] (
  [Id] int IDENTITY(10, 10) NOT NULL CONSTRAINT [PK ]]c'] PRIMARY KEY,
  [P ]]id'] int NULL CONSTRAINT [CK ]]p'] CHECK ([P ]]id'] > 0)
)
GO
INSERT INTO [sch ]]é'x].[Chi]]ld 'C'] ([P ]]id']) VALUES (1), (2), (99)
GO
ALTER TABLE [sch ]]é'x].[Chi]]ld 'C'] WITH NOCHECK ADD CONSTRAINT [FK ]]x'] FOREIGN KEY ([P ]]id']) REFERENCES [sch ]]é'x].[Pár]]ent 'P'] ([I d]] ñ])
GO
ALTER TABLE [sch ]]é'x].[Chi]]ld 'C'] NOCHECK CONSTRAINT [FK ]]x']
GO
CREATE TRIGGER [sch ]]é'x].[tr ]]off'] ON [sch ]]é'x].[Chi]]ld 'C'] AFTER INSERT AS SET NOCOUNT ON
GO
DISABLE TRIGGER [sch ]]é'x].[tr ]]off'] ON [sch ]]é'x].[Chi]]ld 'C']
GO
CREATE VIEW [sch ]]é'x].[v ]]agg'] WITH SCHEMABINDING AS SELECT [P ]]id'], COUNT_BIG(*) AS n FROM [sch ]]é'x].[Chi]]ld 'C'] GROUP BY [P ]]id']
GO
CREATE UNIQUE CLUSTERED INDEX [CIX ]]v'] ON [sch ]]é'x].[v ]]agg'] ([P ]]id'])
GO
CREATE STATISTICS [ST ]]v'] ON [sch ]]é'x].[v ]]agg'] (n)
GO
CREATE TABLE [sch ]]é'x].[Pri]]ce 'T'] (
  Id int NOT NULL CONSTRAINT [PK ]]t'] PRIMARY KEY,
  Amount int NOT NULL,
  [Valid ]]From'] datetime2 GENERATED ALWAYS AS ROW START HIDDEN NOT NULL,
  [Valid ]]To'] datetime2 GENERATED ALWAYS AS ROW END NOT NULL,
  PERIOD FOR SYSTEM_TIME ([Valid ]]From'], [Valid ]]To'])
) WITH (SYSTEM_VERSIONING = ON (HISTORY_TABLE = [sch ]]é'x].[Pri]]ce 'H'], HISTORY_RETENTION_PERIOD = 3 DAYS))
GO
INSERT INTO [sch ]]é'x].[Pri]]ce 'T'] (Id, Amount) VALUES (1, 1), (2, 2)
GO
UPDATE [sch ]]é'x].[Pri]]ce 'T'] SET Amount = Amount + 1
GO
EXEC sys.sp_addextendedproperty @name = N'Desc ]''x', @value = N'ñ', @level0type = N'SCHEMA', @level0name = N'sch ]é''x', @level1type = N'TABLE', @level1name = N'Pár]ent ''P''', @level2type = N'COLUMN', @level2name = N'I d] ñ'
GO
-- line 942
INSERT INTO [sch ]]é'x].[Chi]]ld 'C'] ([P ]]id']) OUTPUT inserted.Id VALUES (NULL)
GO
-- line 956
CREATE SCHEMA ven
GO
CREATE SCHEMA other
GO
CREATE TABLE ven.T (Id int PRIMARY KEY)
GO
CREATE VIEW ven.vOld AS SELECT Id FROM ven.T
GO
EXEC sp_rename 'ven.vOld', 'vNew'
GO
CREATE PROCEDURE ven.pMoved AS SELECT 1 AS one
GO
ALTER SCHEMA other TRANSFER ven.pMoved
GO
CREATE FUNCTION ven.fOld () RETURNS int AS BEGIN RETURN 1 END
GO
ALTER SCHEMA other TRANSFER ven.fOld
GO
EXEC sp_rename 'other.fOld', 'fNew'
GO
CREATE TRIGGER ven.trOld ON ven.T AFTER INSERT AS SET NOCOUNT ON
GO
EXEC sp_rename 'ven.trOld', 'trNew'
GO
-- line 990
CREATE SCHEMA app
GO
CREATE TABLE app.T (Id int PRIMARY KEY)
GO
CREATE USER cedge_u WITHOUT LOGIN WITH DEFAULT_SCHEMA = app
GO
ALTER ROLE db_owner ADD MEMBER cedge_u
GO
EXECUTE AS USER = 'cedge_u'
GO
CREATE VIEW vT AS SELECT Id FROM T
GO
CREATE FUNCTION fT () RETURNS TABLE AS RETURN (SELECT Id FROM T)
GO
CREATE TRIGGER trT ON T AFTER INSERT AS SET NOCOUNT ON
GO
REVERT
GO
-- line 1019
CREATE TABLE dbo.Cfg (K int PRIMARY KEY, V int NOT NULL)
GO
INSERT dbo.Cfg VALUES (1, 42)
GO
CREATE FUNCTION dbo.fnCfg() RETURNS int WITH SCHEMABINDING AS BEGIN RETURN (SELECT V FROM dbo.Cfg WHERE K = 1) END
GO
CREATE TABLE dbo.Item (Id int PRIMARY KEY, V int NOT NULL CONSTRAINT DF_Item_V DEFAULT (dbo.fnCfg()))
GO
INSERT dbo.Item (Id) VALUES (1)
GO
CREATE TABLE dbo.Own (Id int PRIMARY KEY, Prev int NULL)
GO
CREATE FUNCTION dbo.fnMax() RETURNS int WITH SCHEMABINDING AS BEGIN RETURN (SELECT MAX(Id) FROM dbo.Own) END
GO
ALTER TABLE dbo.Own ADD CONSTRAINT DF_Own_Prev DEFAULT (dbo.fnMax()) FOR Prev
GO
INSERT dbo.Own (Id) VALUES (1)
GO
INSERT dbo.Own (Id) VALUES (2)
GO
-- line 1042
INSERT dbo.Item (Id) OUTPUT inserted.V VALUES (2)
GO
-- line 1043
INSERT dbo.Own (Id) OUTPUT inserted.Prev VALUES (3)
GO
-- line 1053
CREATE TABLE dbo.P (Id int NOT NULL CONSTRAINT PK_P PRIMARY KEY NONCLUSTERED, Code int NOT NULL CONSTRAINT UQ_P UNIQUE NONCLUSTERED)
GO
CREATE CLUSTERED INDEX CIX_P ON dbo.P (Code)
GO
INSERT dbo.P VALUES (1, 10), (2, 20)
GO
CREATE TABLE dbo.C (Id int NOT NULL, PId int NULL CONSTRAINT FK_C_P REFERENCES dbo.P (Id), PCode int NULL CONSTRAINT FK_C_Code REFERENCES dbo.P (Code))
GO
INSERT dbo.C VALUES (1, 1, 10)
GO
ALTER INDEX PK_P ON dbo.P DISABLE
GO
ALTER INDEX UQ_P ON dbo.P DISABLE
GO
-- line 1076
CREATE TABLE dbo.Person (Id int PRIMARY KEY, Name nvarchar(50)) AS NODE
GO
CREATE TABLE dbo.Knows (Since int) AS EDGE
GO
INSERT dbo.Person VALUES (1, N'a'), (2, N'b')
GO
INSERT dbo.Knows VALUES ((SELECT $node_id FROM dbo.Person WHERE Id = 1), (SELECT $node_id FROM dbo.Person WHERE Id = 2), 2020)
GO
-- line 1093
CREATE TABLE dbo.L (Id int NOT NULL, V int NULL) WITH (LEDGER = ON (APPEND_ONLY = ON))
GO
INSERT dbo.L VALUES (1, 1), (2, 2)
GO
-- line 1108
CREATE SCHEMA app
GO
CREATE TABLE app.T (Id int PRIMARY KEY)
GO
INSERT app.T VALUES (1)
GO
CREATE USER cv2_u WITHOUT LOGIN WITH DEFAULT_SCHEMA = app
GO
ALTER ROLE db_owner ADD MEMBER cv2_u
GO
EXECUTE AS USER = 'cv2_u'
GO
CREATE VIEW app.vQ AS SELECT Id FROM T
GO
CREATE FUNCTION app.fQ() RETURNS TABLE AS RETURN SELECT Id FROM T
GO
REVERT
GO
-- line 1137
CREATE SCHEMA app
GO
CREATE TABLE app.T (Id int PRIMARY KEY)
GO
CREATE USER cv2_u WITHOUT LOGIN WITH DEFAULT_SCHEMA = app
GO
ALTER ROLE db_owner ADD MEMBER cv2_u
GO
EXECUTE AS USER = 'cv2_u'
GO
CREATE PROCEDURE pS WITH EXECUTE AS SELF AS SELECT Id FROM T
GO
CREATE VIEW vOk AS SELECT Id FROM T
GO
REVERT
GO
-- line 1167
CREATE SCHEMA app
GO
CREATE TABLE app.T (Id int PRIMARY KEY)
GO
CREATE USER cv2_u WITHOUT LOGIN WITH DEFAULT_SCHEMA = app
GO
ALTER ROLE db_owner ADD MEMBER cv2_u
GO
EXECUTE AS USER = 'cv2_u'
GO
CREATE PROCEDURE app.pS WITH EXECUTE AS SELF AS SELECT Id FROM app.T
GO
REVERT
GO
-- line 1195
CREATE SCHEMA app
GO
CREATE TABLE app.T (Id int PRIMARY KEY)
GO
INSERT app.T VALUES (1)
GO
CREATE USER cv3_u WITHOUT LOGIN WITH DEFAULT_SCHEMA = app
GO
ALTER ROLE db_owner ADD MEMBER cv3_u
GO
CREATE PROCEDURE app.pN WITH EXECUTE AS 'cv3_u' AS SELECT Id FROM app.T
GO
EXECUTE AS USER = 'cv3_u'
GO
CREATE PROCEDURE pNU WITH EXECUTE AS 'cv3_u' AS SELECT Id FROM T
GO
CREATE VIEW vOk AS SELECT Id FROM T
GO
REVERT
GO
CREATE PROCEDURE app.pD WITH EXECUTE AS 'dbo' AS SELECT Id FROM app.T
GO
CREATE PROCEDURE app.pO WITH EXECUTE AS OWNER AS SELECT Id FROM app.T
GO
CREATE FUNCTION app.fN() RETURNS int WITH EXECUTE AS 'cv3_u' AS BEGIN RETURN 7 END
GO
CREATE VIEW app.vF AS SELECT app.fN() AS x
GO
CREATE TABLE app.T2 (Id int PRIMARY KEY, DnoDF int NOT NULL CONSTRAINT DF_T2_D DEFAULT (app.fN()))
GO
INSERT app.T2 (Id) VALUES (1)
GO
-- line 1247
CREATE SCHEMA app
GO
CREATE TABLE app.T (Id int PRIMARY KEY)
GO
INSERT app.T VALUES (1)
GO
CREATE USER cv4_u WITHOUT LOGIN WITH DEFAULT_SCHEMA = app
GO
ALTER ROLE db_owner ADD MEMBER cv4_u
GO
CREATE PROCEDURE app.pN WITH EXECUTE AS 'cv4_u' AS SELECT Id FROM app.T
GO
EXECUTE AS USER = 'cv4_u'
GO
CREATE PROCEDURE pNU WITH EXECUTE AS 'cv4_u' AS SELECT Id FROM T
GO
REVERT
GO
CREATE PROCEDURE app.pD WITH EXECUTE AS 'dbo' AS SELECT Id FROM app.T
GO
CREATE FUNCTION app.fN() RETURNS int WITH EXECUTE AS 'cv4_u' AS BEGIN RETURN 7 END
GO
CREATE VIEW app.vF AS SELECT app.fN() AS x
GO
CREATE TABLE app.T2 (Id int PRIMARY KEY, D int NOT NULL CONSTRAINT DF_T2_D DEFAULT (app.fN()))
GO
INSERT app.T2 (Id) VALUES (1)
GO
-- line 1292
CREATE TABLE dbo.P (Id int PRIMARY KEY)
GO
CREATE TABLE dbo.C (Id int PRIMARY KEY, P int NULL CONSTRAINT FK_C_P REFERENCES dbo.P (Id))
GO
INSERT dbo.P VALUES (1)
GO
INSERT dbo.C VALUES (1, 1)
GO
EXEC sys.sp_addextendedproperty @name = N'dbine_delta_untrusted', @value = N'[dbo].[C]', @level0type = N'SCHEMA', @level0name = N'dbo', @level1type = N'TABLE', @level1name = N'C', @level2type = N'CONSTRAINT', @level2name = N'FK_C_P'
GO
EXEC sys.sp_addextendedproperty @name = N'MS_Description', @value = N'hijo', @level0type = N'SCHEMA', @level0name = N'dbo', @level1type = N'TABLE', @level1name = N'C', @level2type = N'CONSTRAINT', @level2name = N'FK_C_P'
GO
-- line 1318
CREATE SCHEMA app
GO
CREATE TABLE app.T (Id int PRIMARY KEY)
GO
CREATE TABLE app.Log (Id int)
GO
INSERT app.T VALUES (1)
GO
CREATE USER cv3_u WITHOUT LOGIN WITH DEFAULT_SCHEMA = app
GO
ALTER ROLE db_owner ADD MEMBER cv3_u
GO
EXECUTE AS USER = 'cv3_u'
GO
CREATE TRIGGER trS ON T WITH EXECUTE AS SELF AFTER INSERT AS INSERT Log SELECT Id FROM inserted
GO
CREATE FUNCTION fS() RETURNS int WITH /* x */ EXEC
  -- y
  AS self AS BEGIN RETURN (SELECT COUNT(*) FROM T) END
GO
CREATE PROCEDURE pOld WITH EXECUTE AS SELF AS SELECT Id FROM T
GO
CREATE PROCEDURE pOk AS SELECT Id FROM T
GO
REVERT
GO
EXEC sp_rename 'app.pOld', 'pNew'
GO
-- line 1365
CREATE SCHEMA app
GO
CREATE SCHEMA other
GO
CREATE TABLE app.T (Id int PRIMARY KEY)
GO
CREATE TABLE other.T (Id int PRIMARY KEY)
GO
INSERT app.T VALUES (1)
GO
INSERT other.T VALUES (2)
GO
CREATE USER cv3_u WITHOUT LOGIN WITH DEFAULT_SCHEMA = app
GO
ALTER ROLE db_owner ADD MEMBER cv3_u
GO
EXECUTE AS USER = 'cv3_u'
GO
CREATE VIEW vX AS SELECT Id FROM T
GO
CREATE VIEW vR AS SELECT Id FROM T
GO
REVERT
GO
ALTER SCHEMA other TRANSFER app.vX
GO
EXEC sp_rename 'app.vR', 'vR2'
GO
-- line 1410
CREATE TABLE dbo.Rate (K int PRIMARY KEY, R int NOT NULL)
GO
INSERT dbo.Rate VALUES (1, 3)
GO
CREATE VIEW dbo.vRate WITH SCHEMABINDING AS SELECT K, R FROM dbo.Rate
GO
CREATE FUNCTION dbo.fnRate() RETURNS int WITH SCHEMABINDING AS BEGIN RETURN (SELECT R FROM dbo.vRate WHERE K = 1) END
GO
CREATE FUNCTION dbo.fnOk(@q int) RETURNS bit WITH SCHEMABINDING AS BEGIN RETURN CASE WHEN @q <= (SELECT MAX(R) FROM dbo.Rate) * 10 THEN 1 ELSE 0 END END
GO
CREATE TABLE dbo.Ord (Id int PRIMARY KEY, Qty int NOT NULL CONSTRAINT CK_Ord_Qty CHECK (dbo.fnOk(Qty) = 1), Total AS (Qty * dbo.fnRate()), D int NOT NULL CONSTRAINT DF_Ord_D DEFAULT (dbo.fnRate()))
GO
INSERT dbo.Ord (Id, Qty) VALUES (1, 2)
GO
-- line 1441
CREATE SCHEMA app
GO
CREATE TABLE app.T (Id int PRIMARY KEY)
GO
INSERT app.T VALUES (1)
GO
CREATE USER cv6_old WITHOUT LOGIN
GO
CREATE PROCEDURE app.pR WITH EXECUTE AS 'cv6_old' AS SELECT Id FROM app.T
GO
ALTER USER cv6_old WITH NAME = cv6_new
GO
CREATE PROCEDURE app.pC WITH EXECUTE AS 'CV6_NEW' AS SELECT Id FROM app.T
GO
-- line 1474
CREATE USER cv7_u WITHOUT LOGIN
GO
CREATE USER cv8_u WITHOUT LOGIN
GO
CREATE TABLE dbo.T (Id int PRIMARY KEY)
GO
INSERT dbo.T VALUES (1)
GO
CREATE PROCEDURE dbo.pC WITH EXECUTE AS 'CV7_U' AS SELECT Id FROM dbo.T
GO
CREATE FUNCTION dbo.f() RETURNS int WITH EXECUTE AS 'cv8_u' AS BEGIN RETURN 7 END
GO
CREATE FUNCTION dbo.g() RETURNS int AS BEGIN RETURN dbo.f() END
GO
CREATE TABLE dbo.T2 (Id int PRIMARY KEY, DnoDF int NOT NULL CONSTRAINT DF_T2_DnoDF DEFAULT (dbo.g()))
GO
INSERT dbo.T2 (Id) VALUES (1)
GO
-- line 1510
CREATE USER cv9_u WITHOUT LOGIN
GO
CREATE USER cv11_u WITHOUT LOGIN
GO
CREATE FUNCTION dbo.fC(@x int) RETURNS bit WITH EXECUTE AS 'cv9_u' AS BEGIN RETURN 1 END
GO
CREATE TABLE dbo.T (Id int PRIMARY KEY CONSTRAINT CK_T CHECK (dbo.fC(Id) = 1))
GO
INSERT dbo.T VALUES (1)
GO
CREATE TABLE dbo.Other (Id int PRIMARY KEY)
GO
CREATE FUNCTION dbo.f() RETURNS int WITH EXECUTE AS 'cv11_u' AS BEGIN RETURN 7 END
GO
CREATE FUNCTION dbo.g() RETURNS int AS BEGIN RETURN dbo.f() + (SELECT COUNT(*) FROM dbo.Other) END
GO
CREATE TABLE dbo.T2 (Id int PRIMARY KEY, DgDF int NOT NULL CONSTRAINT DF_T2_DgDF DEFAULT (dbo.g()))
GO
INSERT dbo.T2 (Id) VALUES (1)
GO
-- line 1547
CREATE USER cv4_u WITHOUT LOGIN
GO
-- line 1548
CREATE USER cv6_new WITHOUT LOGIN
GO
-- line 1551
ALTER DATABASE CURRENT COLLATE Latin1_General_CS_AS
GO
CREATE USER cv7_u WITHOUT LOGIN
GO
-- line 1559
CREATE USER cv5_u WITHOUT LOGIN
GO
CREATE FUNCTION dbo.fN() RETURNS int WITH EXECUTE AS 'cv5_u' AS BEGIN RETURN 7 END
GO
CREATE TABLE dbo.T (Id int PRIMARY KEY, X AS (Id + dbo.fN()))
GO

-- source: crates/drivers/sqlserver/tests/compare.rs
-- line 52
CREATE TYPE dbo.Email FROM nvarchar(120) NOT NULL;
CREATE TYPE dbo.Lineas AS TABLE (
    id int NOT NULL PRIMARY KEY,
    cant int NOT NULL CHECK (cant > 0),
    nota nvarchar(50) NULL DEFAULT N'-'
);
CREATE SEQUENCE dbo.seq_folio AS bigint START WITH 100 INCREMENT BY 5 CACHE 10;
GO
CREATE TABLE dbo.docs (
    id int NOT NULL CONSTRAINT PK_docs PRIMARY KEY,
    codigo varchar(20) NOT NULL,
    titulo nvarchar(200) NOT NULL,
    cuerpo nvarchar(max) NULL,
    autor nvarchar(100) NULL,
    fecha date NOT NULL,
    CONSTRAINT UQ_docs_codigo UNIQUE (codigo),
    CONSTRAINT CK_docs_fecha CHECK (fecha >= '2000-01-01')
);
CREATE INDEX IX_docs_fecha ON dbo.docs (fecha DESC) INCLUDE (titulo);
CREATE INDEX IX_docs_autor ON dbo.docs (autor) WITH (FILLFACTOR = 80, DATA_COMPRESSION = PAGE);
CREATE SYNONYM dbo.syn_docs FOR dbo.docs;
CREATE TABLE dbo.xmldocs (id int NOT NULL CONSTRAINT PK_xmldocs PRIMARY KEY CLUSTERED, doc xml NULL);
CREATE PRIMARY XML INDEX PX_xmldocs ON dbo.xmldocs (doc);
CREATE XML INDEX SX_xmldocs_path ON dbo.xmldocs (doc) USING XML INDEX PX_xmldocs FOR PATH;
CREATE TABLE dbo.ventas (id int NOT NULL CONSTRAINT PK_ventas PRIMARY KEY, a int NULL, b int NULL);
CREATE NONCLUSTERED COLUMNSTORE INDEX NCCI_ventas ON dbo.ventas (a, b);
CREATE TABLE dbo.hechos (k int NOT NULL, v decimal(18,2) NULL);
CREATE CLUSTERED COLUMNSTORE INDEX CCI_hechos ON dbo.hechos;
CREATE TABLE dbo.geo (id int NOT NULL CONSTRAINT PK_geo PRIMARY KEY CLUSTERED, g geometry NULL);
CREATE SPATIAL INDEX SP_geo ON dbo.geo (g) USING GEOMETRY_GRID
    WITH (BOUNDING_BOX = (0, 0, 100, 100), GRIDS = (LEVEL_1 = LOW, LEVEL_2 = MEDIUM, LEVEL_3 = MEDIUM, LEVEL_4 = HIGH), CELLS_PER_OBJECT = 8);
GO
-- line 86
CREATE FULLTEXT CATALOG cat_docs WITH ACCENT_SENSITIVITY = OFF AS DEFAULT;
CREATE FULLTEXT STOPLIST sl_docs FROM SYSTEM STOPLIST;
ALTER FULLTEXT STOPLIST sl_docs ADD 'dbine' LANGUAGE 1033;
ALTER FULLTEXT STOPLIST sl_docs DROP 'and' LANGUAGE 1033;
CREATE FULLTEXT INDEX ON dbo.docs (titulo, cuerpo LANGUAGE 3082) KEY INDEX PK_docs ON cat_docs
    WITH (CHANGE_TRACKING = MANUAL, STOPLIST = sl_docs);
GO
-- line 95
CREATE TYPE dbo.Email FROM nvarchar(100) NULL;
CREATE SEQUENCE dbo.seq_folio AS bigint START WITH 1 INCREMENT BY 1;
CREATE SEQUENCE dbo.seq_extra AS int;
GO
CREATE TABLE dbo.docs (
    id int NOT NULL CONSTRAINT PK_docs PRIMARY KEY,
    codigo varchar(20) NOT NULL,
    titulo nvarchar(200) NOT NULL,
    cuerpo nvarchar(max) NULL,
    autor nvarchar(100) NULL,
    fecha date NOT NULL,
    CONSTRAINT CK_docs_fecha CHECK (fecha >= '1990-01-01')
);
CREATE UNIQUE INDEX UQ_docs_codigo ON dbo.docs (codigo);
CREATE INDEX IX_docs_fecha ON dbo.docs (fecha DESC);
CREATE INDEX IX_docs_autor ON dbo.docs (autor);
CREATE TABLE dbo.xmldocs (id int NOT NULL CONSTRAINT PK_xmldocs PRIMARY KEY CLUSTERED, doc xml NULL);
CREATE PRIMARY XML INDEX PX_xmldocs ON dbo.xmldocs (doc);
CREATE TABLE dbo.ventas (id int NOT NULL CONSTRAINT PK_ventas PRIMARY KEY, a int NULL, b int NULL);
CREATE TABLE dbo.hechos (k int NOT NULL, v decimal(18,2) NULL);
CREATE TABLE dbo.geo (id int NOT NULL CONSTRAINT PK_geo PRIMARY KEY CLUSTERED, g geometry NULL);
CREATE SPATIAL INDEX SP_geo ON dbo.geo (g) USING GEOMETRY_GRID
    WITH (BOUNDING_BOX = (0, 0, 50, 50), GRIDS = (LEVEL_1 = LOW, LEVEL_2 = MEDIUM, LEVEL_3 = MEDIUM, LEVEL_4 = HIGH), CELLS_PER_OBJECT = 8);
GO
-- line 121
CREATE FULLTEXT CATALOG cat_docs WITH ACCENT_SENSITIVITY = ON AS DEFAULT;
CREATE FULLTEXT STOPLIST sl_docs FROM SYSTEM STOPLIST;
CREATE FULLTEXT INDEX ON dbo.docs (titulo) KEY INDEX PK_docs ON cat_docs WITH (STOPLIST = SYSTEM);
GO
-- line 485
CREATE SYNONYM [dbo].[syn_docs] FOR [dbo].[docs];
GO
-- line 489
CREATE TYPE [dbo].[Email] FROM nvarchar(120) NOT NULL;
GO
-- line 493
CREATE TYPE [dbo].[Lineas] AS TABLE (
    [id] int NOT NULL,
    [cant] int NOT NULL,
    [nota] nvarchar(50) DEFAULT (N'-') NULL,
    PRIMARY KEY CLUSTERED ([id]),
    CHECK ([cant]>(0))
);
GO
-- line 629
create database
GO
-- line 633
CREATE TYPE dbo.Email FROM nvarchar(120) NOT NULL;
         CREATE TYPE dbo.Lineas AS TABLE (id int NOT NULL PRIMARY KEY, cant int NOT NULL);
         CREATE TABLE dbo.docs (id int NOT NULL PRIMARY KEY, fecha date NOT NULL, CONSTRAINT ck_docs_fecha CHECK (fecha >= '2000-01-01'));
GO
-- line 727
CREATE TABLE dbo.clientes (id int NOT NULL CONSTRAINT PK_clientes PRIMARY KEY, nombre nvarchar(50) NULL);
GO
-- line 730
CREATE TABLE dbo.EntityChangeDetails (
                 Id bigint NOT NULL CONSTRAINT PK_EntityChangeDetails PRIMARY KEY FMT_pk,
                 Module nvarchar(50) NULL, FieldCode nvarchar(50) NULL, ValueType int NULL,
                 EntityChangeId bigint NOT NULL);
             FMT_x
             CREATE NONCLUSTERED INDEX IX_EntityChangeDetails_EntityChangeId ON dbo.EntityChangeDetails (EntityChangeId)
                 INCLUDE (Id, Module, FieldCode, ValueType);
GO
-- line 737
CREATE CLUSTERED COLUMNSTORE INDEX CCI_EntityChangeDetails ON dbo.EntityChangeDetails;
GO
-- line 742
CREATE TABLE dbo.clientes (id int NOT NULL CONSTRAINT PK_clientes PRIMARY KEY, nombre nvarchar(50) NULL);
FMT_x
GO
-- line 748
CREATE TABLE dbo.clientes (id int NOT NULL CONSTRAINT PK_clientes PRIMARY KEY, nombre nvarchar(50) NULL);
FMT_x
GO
-- line 753
CREATE TABLE dbo.ecd_clustered (Id bigint NOT NULL PRIMARY KEY CLUSTERED, Module nvarchar(50) NULL, EntityChangeId bigint NOT NULL);
                 CREATE INDEX IX_ecd_clustered ON dbo.ecd_clustered (EntityChangeId) INCLUDE (Id, Module);
GO
-- line 931
CREATE SCHEMA Alerts;
GO
CREATE TABLE Alerts.RuleConfigurationAudit (
    Id bigint NOT NULL CONSTRAINT PK_RuleConfigurationAudit PRIMARY KEY FMT_pk,
    RuleId int NOT NULL, Changed datetime2 NULL);
CREATE INDEX IX_RuleConfigurationAudit_RuleId ON Alerts.RuleConfigurationAudit (RuleId);
CREATE TABLE Alerts.RuleScenario (Id bigint NOT NULL CONSTRAINT PK_RuleScenario PRIMARY KEY FMT_pk, Name nvarchar(50) NULL);
FMT_x
CREATE TABLE Alerts.AuditNote (
    Id int NOT NULL CONSTRAINT PK_AuditNote PRIMARY KEY,
    AuditId bigint NOT NULL, ScenarioId bigint NULL,
    CONSTRAINT FK_AuditNote_Audit FOREIGN KEY (AuditId) REFERENCES Alerts.RuleConfigurationAudit (Id) ON DELETE CASCADE);
ALTER TABLE Alerts.AuditNote WITH NOCHECK ADD CONSTRAINT FK_AuditNote_Scenario FOREIGN KEY (ScenarioId) REFERENCES Alerts.RuleScenario (Id);
INSERT INTO Alerts.RuleConfigurationAudit VALUES (1, 10, NULL), (2, 20, SYSDATETIME());
INSERT INTO Alerts.RuleScenario VALUES (1, N'uno'), (2, N'dos');
INSERT INTO Alerts.AuditNote VALUES (1, 1, 1), (2, 2, NULL);
GO
-- line 948
CREATE CLUSTERED COLUMNSTORE INDEX CCI_RuleConfigurationAudit ON Alerts.RuleConfigurationAudit;
CREATE CLUSTERED COLUMNSTORE INDEX CCI_RuleScenario ON Alerts.RuleScenario;
GO
-- line 1099
CREATE TYPE dbo.Codigo FROM varchar(10) NULL;
CREATE SEQUENCE dbo.seq_pedidos AS int START WITH 1;
GO
CREATE TABLE dbo.clientes (
    id int NOT NULL CONSTRAINT PK_clientes PRIMARY KEY,
    nombre nvarchar(50) NOT NULL,
    email nvarchar(100) NULL,
    telefono varchar(20) NULL,
    edad int NULL,
    saldo decimal(10,2) NULL CONSTRAINT DF_clientes_saldo DEFAULT (0),
    notas nvarchar(200) NULL,
    CONSTRAINT CK_clientes_edad CHECK (edad >= 0),
    CONSTRAINT CK_clientes_saldo CHECK (saldo >= 0)
);
CREATE INDEX IX_clientes_email ON dbo.clientes (email);
CREATE INDEX IX_clientes_nombre ON dbo.clientes (nombre) INCLUDE (email);
CREATE INDEX IX_clientes_telefono ON dbo.clientes (telefono);
CREATE INDEX IX_clientes_edad ON dbo.clientes (edad) INCLUDE (notas) WHERE notas IS NOT NULL;
CREATE TABLE dbo.pedidos (
    id int NOT NULL CONSTRAINT PK_pedidos PRIMARY KEY,
    cliente_id int NOT NULL,
    total decimal(10,2) NULL,
    CONSTRAINT FK_pedidos_clientes FOREIGN KEY (cliente_id) REFERENCES dbo.clientes (id)
);
CREATE TABLE dbo.categorias (
    id int NOT NULL CONSTRAINT PK_categorias PRIMARY KEY,
    codigo dbo.Codigo,
    padre_id int NULL CONSTRAINT FK_categorias_padre REFERENCES dbo.categorias (id)
);
CREATE TABLE dbo.productos (
    id int NOT NULL CONSTRAINT PK_productos PRIMARY KEY,
    categoria_id int NULL CONSTRAINT FK_productos_categorias REFERENCES dbo.categorias (id)
);
CREATE TABLE dbo.etiquetas (
    id int NOT NULL CONSTRAINT PK_etiquetas PRIMARY KEY,
    categoria_id int NULL,
    CONSTRAINT FK_etiquetas_categorias FOREIGN KEY (categoria_id) REFERENCES dbo.categorias (id) ON DELETE CASCADE
);
INSERT INTO dbo.categorias VALUES (1, 'a', NULL), (2, 'b', 1);
INSERT INTO dbo.productos VALUES (1, 2);
INSERT INTO dbo.etiquetas VALUES (1, 1);
GO
CREATE VIEW dbo.v_clientes AS SELECT id, nombre FROM dbo.clientes;
GO
CREATE VIEW dbo.v_clientes_top AS SELECT TOP 10 id FROM dbo.v_clientes ORDER BY id;
GO
CREATE VIEW dbo.v_categorias AS SELECT id, codigo FROM dbo.categorias;
GO
CREATE FUNCTION dbo.fn_total(@id int) RETURNS decimal(10,2) AS BEGIN RETURN (SELECT SUM(total) FROM dbo.pedidos WHERE cliente_id = @id); END;
GO
CREATE PROCEDURE dbo.sp_limpiar AS DELETE FROM dbo.pedidos WHERE total IS NULL;
GO
CREATE TRIGGER dbo.tg_pedidos ON dbo.pedidos AFTER INSERT AS BEGIN SET NOCOUNT ON; END;
GO
CREATE SYNONYM dbo.syn_clientes FOR dbo.clientes;
GO

-- source: crates/drivers/sqlserver/tests/cross_database.rs
-- line 44
CREATE DATABASE dbine_xdb_a
GO
-- line 45
CREATE DATABASE dbine_xdb_b
GO
-- line 46
CREATE TABLE dbine_xdb_a.dbo.t (id INT PRIMARY KEY, name NVARCHAR(10)); INSERT INTO dbine_xdb_a.dbo.t VALUES (1, N'uno'), (2, N'dos')
GO
-- line 47
CREATE TABLE dbine_xdb_b.dbo.u (id INT PRIMARY KEY, amount DECIMAL(10,2)); INSERT INTO dbine_xdb_b.dbo.u VALUES (1, 10.5), (2, 20)
GO

-- source: crates/drivers/sqlserver/tests/data_script.rs
-- line 99
CREATE DATABASE [FMT_db]
GO
-- line 104
CREATE TABLE dbo.datos (
            id int IDENTITY PRIMARY KEY, sv sql_variant, b varbinary(10), dt datetime2(7),
            dto datetimeoffset(7), t time(7), doble AS (id * 2), rv rowversion,
            big varbinary(max), long_txt nvarchar(max)
        )
GO
-- line 113
INSERT INTO dbo.datos (sv, b, dt, dto, t) VALUES
            (CAST(5 AS sql_variant), 0x, '2024-01-02 03:04:05.1234567', '2024-01-02 03:04:05.1234567 +05:30', '23:59:59.9999999'),
            (CAST(N'txt' AS sql_variant), 0x0A0B, '0001-01-01', '9999-12-30 00:00:00 -14:00', '00:00:00'),
            (NULL, NULL, NULL, NULL, NULL)
GO
-- line 121
INSERT INTO dbo.datos (big, long_txt) VALUES (
            CAST(REPLICATE(CAST(0x00FF2780DEADBEEF AS varbinary(max)), 131072) AS varbinary(max)),
            REPLICATE(CAST(N'ñ''x\' AS nvarchar(max)), 50000))
GO

-- source: crates/drivers/sqlserver/tests/delta.rs
-- line 280
CREATE TABLE dbo.t (id int NOT NULL PRIMARY KEY, a int NOT NULL, c nvarchar(50) NOT NULL, d varchar(100) NULL,
    e decimal(18,4) NULL, big nvarchar(max) NULL)
GO
-- line 296
CREATE TABLE dbo.t (id int NOT NULL PRIMARY KEY, a int NOT NULL, c nvarchar(50) NOT NULL, d varchar(100) NULL,
    e decimal(18,4) NULL, big nvarchar(max) NULL)
GO
CREATE TABLE dbo.base (id int NOT NULL PRIMARY KEY, a int NOT NULL, c nvarchar(50) NOT NULL, d varchar(100) NULL,
    e decimal(18,4) NULL, big nvarchar(max) NULL)
GO
-- line 302
INSERT INTO dbo.base WITH (TABLOCK) (id, a, c, d, e, big) SELECT id, a, c, d, e, big FROM [dbine_delta_src].dbo.t;
GO
-- line 363
ALTER DATABASE [FMT_db] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE [FMT_db]
GO
-- line 391
CREATE TABLE dbo.s (k varchar(20) COLLATE Latin1_General_CS_AS PRIMARY KEY, v int)
GO
INSERT INTO dbo.s VALUES ('a', 1), ('B', 2)
GO
-- line 392
CREATE TABLE dbo.s (k varchar(20) COLLATE Latin1_General_CI_AS PRIMARY KEY, v int)
GO
INSERT INTO dbo.s VALUES ('a', 1), ('B', 2)
GO
-- line 422
CREATE TABLE dbo.f (k float PRIMARY KEY, v int)
GO
-- line 429
CREATE TABLE dbo.nk (k int NOT NULL, v int)
GO
-- line 448
CREATE TABLE dbo.p (id int IDENTITY PRIMARY KEY, v nvarchar(20) NOT NULL, parent int NULL REFERENCES dbo.p(id))
             GO
             CREATE TABLE dbo.child (id int PRIMARY KEY, p int NOT NULL CONSTRAINT fk_child_p REFERENCES dbo.p(id))
             GO
             CREATE TABLE dbo.audit (n int)
             GO
             CREATE TRIGGER dbo.p_audit ON dbo.p AFTER INSERT, UPDATE, DELETE AS INSERT INTO dbo.audit VALUES (1)
GO
-- line 460
INSERT INTO dbo.p (v) VALUES (N'uno'), (N'dos'), (N'tres')
GO
-- line 463
INSERT INTO dbo.p (v) VALUES (N'uno'), (N'DOS')
GO
INSERT INTO dbo.child VALUES (1, 2)
GO
TRUNCATE TABLE dbo.audit
GO
-- line 534
INSERT INTO dbo.p (v) VALUES (N'cuatro')
GO
-- line 539
ALTER DATABASE [FMT_db] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE [FMT_db]
GO
-- line 577
ALTER DATABASE [FMT_db] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE [FMT_db]
GO
-- line 763
CREATE TABLE dbo.nh (id int NOT NULL PRIMARY KEY, a varchar(10) NULL, b varchar(10) NULL, c varbinary(10) NULL, d int NULL, e nvarchar(max) NULL)
GO
-- line 785
CREATE TABLE dbo.ci (k varchar(20) COLLATE Latin1_General_CI_AS NOT NULL PRIMARY KEY, v varchar(20) COLLATE Latin1_General_CI_AS NULL)
                GO
                CREATE TABLE dbo.ci2 (id int PRIMARY KEY, v varchar(20) COLLATE Latin1_General_CI_AS NULL)
GO
-- line 789
INSERT INTO dbo.ci VALUES ('abc','x'),('def','y '),('Ghi','z'),('JKL','w')
GO
INSERT INTO dbo.ci2 VALUES (1,'a'),(2,'b '),(3,'C')
GO
-- line 790
INSERT INTO dbo.ci VALUES ('abc','x '),('def','y'),('ghi','z'),('jkl ','w')
GO
INSERT INTO dbo.ci2 VALUES (1,'a '),(2,'b'),(3,'c')
GO
-- line 807
CREATE TABLE dbo.ed (id bigint PRIMARY KEY, v int)
GO
INSERT INTO dbo.ed SELECT 999 + ROW_NUMBER() OVER (ORDER BY (SELECT NULL)), 1 FROM (SELECT TOP (3000) 1 x FROM sys.all_columns a CROSS JOIN sys.all_columns b) q
GO
-- line 808
CREATE TABLE dbo.ex (id bigint PRIMARY KEY, v int)
GO
-- line 810
INSERT INTO dbo.ed VALUES (-9223372036854775808, 1), (-5, 1), (0, 1), (999, 1), (4000, 1), (9223372036854775807, 1); UPDATE dbo.ed SET v = 7 WHERE id IN (1000, 3999)
GO
-- line 814
INSERT INTO dbo.ex VALUES (-9223372036854775808, 1), (-1, 1), (0, 1), (1, 1), (9223372036854775806, 1), (9223372036854775807, 2)
GO
-- line 815
INSERT INTO dbo.ex VALUES (-1, 5), (0, 1), (1, 1), (9223372036854775806, 1), (9223372036854775807, 1), (42, 1)
GO
-- line 833
CREATE TABLE dbo.nk (k int NULL, v int NULL)
GO
CREATE UNIQUE INDEX ux_nk ON dbo.nk (k)
GO
-- line 837
INSERT INTO dbo.nk VALUES (NULL, 1), (1, 1), (2, 2), (3, 3)
GO
-- line 842
INSERT INTO dbo.nk VALUES (NULL, 999), (1, 1), (2, 2), (3, 3)
GO
-- line 857
CREATE TABLE dbo.nk2 (k int NULL, v int NULL)
GO
CREATE UNIQUE INDEX ux_nk2 ON dbo.nk2 (k)
GO
INSERT INTO dbo.nk2 VALUES (NULL, 1), (0, 2)
GO
-- line 858
CREATE TABLE dbo.nk2 (k int NOT NULL PRIMARY KEY, v int NULL)
GO
INSERT INTO dbo.nk2 VALUES (0, 5)
GO
-- line 871
CREATE TABLE dbo.ck (a int NOT NULL, b varchar(10) NULL, v int NULL)
GO
CREATE UNIQUE INDEX ux_ck ON dbo.ck (b, a)
GO
-- line 875
INSERT INTO dbo.ck VALUES (1, NULL, 10), (1, 'x', 11), (2, NULL, 20), (3, 'y', 30)
GO
-- line 880
INSERT INTO dbo.ck VALUES (1, NULL, 10), (1, 'x', 99), (2, NULL, 21), (3, 'y', 30)
GO
-- line 896
CREATE TABLE dbo.ni (k int PRIMARY KEY, n int IDENTITY, v int)
GO
-- line 902
INSERT INTO dbo.ni (k, v) VALUES (1, 1), (2, 2), (3, 3)
GO
-- line 930
CREATE TABLE dbo.cc (k varchar(20) COLLATE Latin1_General_CS_AS PRIMARY KEY, v int)
GO
INSERT INTO dbo.cc VALUES ('a', 1), ('B', 2), ('c', 3)
GO
-- line 931
CREATE TABLE dbo.cc (k varchar(20) COLLATE Latin1_General_CI_AS PRIMARY KEY, v int)
GO
INSERT INTO dbo.cc VALUES ('a', 1), ('b', 2), ('C', 9)
GO
-- line 954
INSERT INTO dbo.cc VALUES ('A', 4)
GO
-- line 977
CREATE TABLE dbo.idg (id int IDENTITY PRIMARY KEY, v int)
GO
INSERT INTO dbo.idg (v) SELECT TOP (100) 1 FROM sys.all_columns
GO
-- line 988
INSERT INTO dbo.idg (v) VALUES (9)
GO
-- line 997
CREATE TABLE dbo.idg2 (id int IDENTITY PRIMARY KEY, v int)
GO
-- line 1000
CREATE TABLE dbo.idg2 (id int IDENTITY PRIMARY KEY, v int)
GO
INSERT INTO dbo.idg2 (v) VALUES (1), (2), (3)
GO
DELETE FROM dbo.idg2 WHERE id = 3
GO
-- line 1003
INSERT INTO dbo.idg2 (v) VALUES (9)
GO
-- line 1012
INSERT INTO dbo.idg (v) VALUES (4), (5); DELETE FROM dbo.idg WHERE id > 101
GO
-- line 1047
CREATE TABLE dbo.ip (id int IDENTITY PRIMARY KEY, v int)
GO
INSERT INTO dbo.ip (v) VALUES (1), (2), (3), (4), (5)
GO
-- line 1078
CREATE TABLE dbo.p (id int PRIMARY KEY, v nvarchar(20) NOT NULL)
                GO
                CREATE TABLE dbo.ch (id int PRIMARY KEY, p int NOT NULL CONSTRAINT fk_ch_p REFERENCES dbo.p(id) ON DELETE CASCADE)
                GO
                CREATE TABLE dbo.na (id int PRIMARY KEY, p int NOT NULL CONSTRAINT fk_na_p REFERENCES dbo.p(id))
                GO
                INSERT INTO dbo.p VALUES (1, N'a'), (2, N'b'), (3, N'c'), (4, N'd')
                GO
                INSERT INTO dbo.ch VALUES (10, 2), (11, 1)
                GO
                INSERT INTO dbo.na VALUES (20, 4), (21, 1)
GO
-- line 1132
CREATE TABLE dbo.q (id int PRIMARY KEY, v int)
                GO
                CREATE TABLE dbo.aud (n int)
                GO
                CREATE TRIGGER dbo.q_trg ON dbo.q AFTER INSERT, UPDATE, DELETE AS INSERT INTO dbo.aud VALUES (1)
                GO
                CREATE TABLE dbo.q2 (id int PRIMARY KEY, q int NULL)
                GO
                INSERT INTO dbo.q VALUES (1, 1), (2, 2)
GO
-- line 1143
INSERT INTO dbo.q2 VALUES (20, 99)
                   GO
                   ALTER TABLE dbo.q2 WITH NOCHECK ADD CONSTRAINT fk_q2_q FOREIGN KEY (q) REFERENCES dbo.q(id)
                   GO
                   DISABLE TRIGGER q_trg ON dbo.q
                   GO
                   TRUNCATE TABLE dbo.aud
GO
-- line 1195
CREATE TABLE dbo.p (id int PRIMARY KEY, v nvarchar(20) NOT NULL)
                GO
                CREATE TABLE dbo.ch (id int PRIMARY KEY, p int NOT NULL CONSTRAINT fk_ch_p REFERENCES dbo.p(id) ON DELETE CASCADE)
                GO
                CREATE TABLE dbo.na (id int PRIMARY KEY, p int NOT NULL CONSTRAINT fk_na_p REFERENCES dbo.p(id))
                GO
                INSERT INTO dbo.p VALUES (1, N'a'), (2, N'b'), (4, N'd')
                GO
                INSERT INTO dbo.ch VALUES (10, 1)
                GO
                INSERT INTO dbo.na VALUES (20, 2), (21, 4)
GO
-- line 1209
INSERT INTO dbo.p VALUES (3, N'c'); INSERT INTO dbo.ch VALUES (30, 3)
GO
-- line 1255
CREATE TABLE dbo.p2 (id int PRIMARY KEY, code varchar(10) NOT NULL CONSTRAINT uq_p2_code UNIQUE)
                GO
                CREATE TABLE dbo.ch2 (id int PRIMARY KEY, code varchar(10) NULL
                                      CONSTRAINT fk_ch2_code REFERENCES dbo.p2(code) ON DELETE CASCADE ON UPDATE NO ACTION)
                GO
                INSERT INTO dbo.p2 VALUES (1, 'X'), (2, 'Z')
                GO
                INSERT INTO dbo.ch2 VALUES (10, 'X'), (11, 'Z')
GO
-- line 1324
ALTER TABLE dbo.na NOCHECK CONSTRAINT fk_na_p; DELETE FROM dbo.p WHERE id = 4; ALTER TABLE dbo.na CHECK CONSTRAINT fk_na_p
GO
-- line 1394
CREATE TABLE dbo.p (id int PRIMARY KEY, v int NOT NULL)
                GO
                CREATE TABLE dbo.ch (id int PRIMARY KEY, p int NOT NULL CONSTRAINT fk_ch_p REFERENCES dbo.p(id))
                GO
                INSERT INTO dbo.p VALUES (1, 1), (2, 2)
                GO
                INSERT INTO dbo.ch VALUES (10, 1)
GO
-- line 1404
ALTER TABLE dbo.ch NOCHECK CONSTRAINT fk_ch_p
                   GO
                   INSERT INTO dbo.ch VALUES (20, 77)
                   GO
                   ALTER TABLE dbo.ch CHECK CONSTRAINT fk_ch_p
GO
-- line 1463
CREATE TABLE dbo.p4 (id int PRIMARY KEY, v int NOT NULL)
                GO
                CREATE TABLE dbo.ch4 (id int PRIMARY KEY, p int NOT NULL CONSTRAINT fk_ch4_p REFERENCES dbo.p4(id))
                GO
                INSERT INTO dbo.p4 SELECT TOP (3000) ROW_NUMBER() OVER (ORDER BY (SELECT NULL)), 1 FROM sys.all_columns a CROSS JOIN sys.all_columns b
                GO
                INSERT INTO dbo.ch4 SELECT id, id FROM dbo.p4
GO
-- line 1473
ALTER TABLE dbo.ch4 NOCHECK CONSTRAINT fk_ch4_p
                   GO
                   UPDATE dbo.ch4 SET p = 99999 WHERE id = 7
                   GO
                   ALTER TABLE dbo.ch4 CHECK CONSTRAINT fk_ch4_p
GO
-- line 1512
CREATE SCHEMA x
                GO
                CREATE TABLE dbo.p (id int PRIMARY KEY, v int NOT NULL)
                GO
                CREATE TABLE dbo.ch (id int PRIMARY KEY, p int NOT NULL CONSTRAINT fk_ch_p REFERENCES dbo.p(id))
                GO
                CREATE TABLE x.ch (id int PRIMARY KEY, p int NOT NULL CONSTRAINT fk_ch_p REFERENCES dbo.p(id))
                GO
                INSERT INTO dbo.p VALUES (1, 1)
                GO
                INSERT INTO dbo.ch VALUES (10, 1)
                GO
                INSERT INTO x.ch VALUES (10, 1)
GO
-- line 1528
INSERT INTO dbo.p VALUES (2, 2); INSERT INTO x.ch VALUES (20, 2)
GO
-- line 1599
CREATE TABLE dbo.p (id int IDENTITY PRIMARY KEY, v int NOT NULL)
                GO
                CREATE TABLE dbo.ch (id int PRIMARY KEY, p int NOT NULL CONSTRAINT fk_ch_p REFERENCES dbo.p(id))
                GO
                INSERT INTO dbo.p (v) VALUES (1), (2), (3)
                GO
                INSERT INTO dbo.ch VALUES (10, 1), (11, 2), (12, 3)
GO
-- line 1614
INSERT INTO dbo.p (v) VALUES (FMT_round);
                 INSERT INTO dbo.ch VALUES (FMT_id, CAST(IDENT_CURRENT('dbo.p') AS int));
                 UPDATE dbo.ch SET p = 1 + FMT_round % 3 WHERE id = 10;
GO
-- line 1682
CREATE TABLE dbo.p (id int PRIMARY KEY, v int NOT NULL)
                GO
                CREATE TABLE dbo.ch (id int PRIMARY KEY, p int NOT NULL CONSTRAINT fk_ch_p REFERENCES dbo.p(id))
                GO
                INSERT INTO dbo.p VALUES (1, 1), (2, 2)
                GO
                INSERT INTO dbo.ch VALUES (10, 1)
GO
-- line 1692
INSERT INTO dbo.p VALUES (3, 3); INSERT INTO dbo.ch VALUES (30, 3)
GO
-- line 1696
ALTER TABLE dbo.ch NOCHECK CONSTRAINT fk_ch_p; INSERT INTO dbo.ch VALUES (30, 3); ALTER TABLE dbo.ch CHECK CONSTRAINT fk_ch_p
GO
-- line 1743
CREATE TABLE dbo.p (id int PRIMARY KEY, v int NOT NULL)
                GO
                CREATE TABLE dbo.ch (id int PRIMARY KEY, p int NOT NULL CONSTRAINT fk_ch_p REFERENCES dbo.p(id))
                GO
                INSERT INTO dbo.p VALUES (1, 1), (2, 2)
                GO
                INSERT INTO dbo.ch VALUES (10, 1)
GO
-- line 1751
INSERT INTO dbo.ch VALUES (20, 2)
GO
-- line 1752
CREATE TABLE dbo.fire (n int NOT NULL)
                   GO
                   INSERT INTO dbo.fire VALUES (0)
                   GO
                   SET QUOTED_IDENTIFIER ON
                   GO
                   CREATE TRIGGER t539 ON DATABASE FOR CREATE_TABLE AS
                   BEGIN
                       SET NOCOUNT ON;
                       IF EVENTDATA().value('(/EVENT_INSTANCE/ObjectName)[1]', 'sysname') LIKE N'[_][_]dbine[_]delta[_]ch[_]%'
                          AND EXISTS (SELECT 1 FROM dbo.fire WHERE n > 0)
                       BEGIN
                           UPDATE dbo.fire SET n = n - 1;
                           ALTER TABLE dbo.ch NOCHECK CONSTRAINT fk_ch_p;
                           ALTER TABLE dbo.ch WITH CHECK CHECK CONSTRAINT fk_ch_p;
                       END
                   END
GO
-- line 1820
CREATE TABLE dbo.p (id int PRIMARY KEY, v int NOT NULL)
                GO
                CREATE TABLE dbo.ch (id int PRIMARY KEY, p int NOT NULL CONSTRAINT fk_ch_p REFERENCES dbo.p(id))
                GO
                INSERT INTO dbo.p VALUES (1, 1), (2, 2)
                GO
                INSERT INTO dbo.ch VALUES (10, 1), (30, 2)
GO
-- line 1828
INSERT INTO dbo.p VALUES (3, 3)
GO
-- line 1833
ALTER TABLE dbo.ch NOCHECK CONSTRAINT fk_ch_p; ALTER TABLE dbo.ch CHECK CONSTRAINT fk_ch_p; EXEC sys.sp_addextendedproperty @name = N'dbine_delta_untrusted', @value = N'[dbo].[ch]',
                @level0type = N'SCHEMA', @level0name = N'dbo', @level1type = N'TABLE', @level1name = N'ch',
                @level2type = N'CONSTRAINT', @level2name = N'fk_ch_p'
GO
-- line 1835
ALTER TABLE dbo.ch WITH CHECK CHECK CONSTRAINT fk_ch_p;
        EXEC sys.sp_dropextendedproperty @name = N'dbine_delta_untrusted', @level0type = N'SCHEMA', @level0name = N'dbo',
             @level1type = N'TABLE', @level1name = N'ch', @level2type = N'CONSTRAINT', @level2name = N'fk_ch_p'
GO

-- source: crates/drivers/sqlserver/tests/dependencies.rs
-- line 74
CREATE TABLE dbo.Clientes (id int PRIMARY KEY, Pepe int CONSTRAINT CK_Pepe CHECK (Pepe > 0), nombre nvarchar(50))
         GO
         CREATE INDEX IX_Pepe ON dbo.Clientes (Pepe)
         GO
         CREATE TABLE dbo.Pedidos (id int PRIMARY KEY, cliente_id int CONSTRAINT FK_Pedidos_Clientes REFERENCES dbo.Clientes (id), Pepe int)
         GO
         CREATE VIEW dbo.vPepe WITH SCHEMABINDING AS SELECT c.id, c.Pepe FROM dbo.Clientes c
         GO
         CREATE VIEW dbo.vNombres AS SELECT nombre FROM dbo.Clientes
         GO
         CREATE PROCEDURE dbo.pPepe AS
           -- only a comment names dbo.Clientes here? no: the query does
           SELECT Pepe
             FROM dbo.Clientes
         GO
         CREATE PROCEDURE dbo.pDinamico AS EXEC sp_executesql N'SELECT Pepe FROM dbo.Clientes'
         GO
         CREATE PROCEDURE dbo.pOtraTabla AS SELECT Pepe FROM dbo.Pedidos
GO
-- line 165
ALTER DATABASE dbine_deps SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE dbine_deps
GO

-- source: crates/drivers/sqlserver/tests/fk_jump.rs
-- line 141
CREATE DATABASE dbine_fk
GO
-- line 144
CREATE TABLE dbo.[Pedidos] (region nvarchar(10), num int, cliente nvarchar(20), PRIMARY KEY (region, num))
GO
-- line 145
CREATE TABLE dbo.lineas (id int PRIMARY KEY, p_num int, p_region nvarchar(10), FOREIGN KEY (p_region, p_num) REFERENCES dbo.[Pedidos] (region, num))
GO
-- line 146
INSERT INTO dbo.[Pedidos] VALUES ('sur', 1, 'Ana'), ('sur', 2, 'Beto'), ('norte', 1, 'Carla')
GO
-- line 147
INSERT INTO dbo.lineas VALUES (10, 1, 'sur'), (11, 1, 'sur'), (12, 1, 'norte'), (13, NULL, NULL)
GO
-- line 193
ALTER DATABASE dbine_fk SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE dbine_fk
GO

-- source: crates/drivers/sqlserver/tests/functions.rs
-- line 86
CREATE FUNCTION dbo.con_iva(@neto decimal(18,2), @pais nchar(2)) RETURNS decimal(18,2) AS BEGIN RETURN @neto * 1.21 END
GO
-- line 91
CREATE FUNCTION dbo.numeros(@hasta int) RETURNS TABLE AS RETURN (SELECT @hasta AS n)
GO

-- source: crates/drivers/sqlserver/tests/health.rs
-- line 50
ALTER DATABASE dbine_health SET AUTO_SHRINK ON
GO
-- line 52
CREATE TABLE dbo.clientes (id int PRIMARY KEY)
GO
-- line 55
CREATE TABLE dbo.pedidos (id int NOT NULL, cliente_id int)
GO
-- line 58
ALTER TABLE dbo.pedidos WITH NOCHECK ADD CONSTRAINT fk_cli FOREIGN KEY (cliente_id) REFERENCES dbo.clientes(id)
GO
-- line 61
CREATE INDEX ix_id ON dbo.pedidos(id); ALTER INDEX ix_id ON dbo.pedidos DISABLE
GO

-- source: crates/drivers/sqlserver/tests/index_toggle.rs
-- line 54
CREATE TABLE dbo.Pedidos (id int CONSTRAINT PK_Pedidos PRIMARY KEY, fecha date)
GO
CREATE INDEX IX_Fecha ON dbo.Pedidos (fecha)
GO
-- line 88
ALTER DATABASE dbine_toggle SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE dbine_toggle
GO

-- source: crates/drivers/sqlserver/tests/integration.rs
-- line 63
IF DB_ID('dbine_t') IS NOT NULL BEGIN ALTER DATABASE dbine_t SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE dbine_t; END
         GO
         CREATE DATABASE dbine_t
GO
-- line 85
IF SUSER_ID('dbine_noaccess') IS NOT NULL DROP LOGIN dbine_noaccess;
         CREATE LOGIN dbine_noaccess WITH PASSWORD = 'Pw_noaccess_123!', CHECK_POLICY = OFF
GO
-- line 102
DECLARE @k nvarchar(max) = N'';
         SELECT @k += N'KILL ' + CAST(session_id AS nvarchar(10)) + N';' FROM sys.dm_exec_sessions WHERE login_name = N'dbine_noaccess';
         EXEC (@k);
         DROP LOGIN dbine_noaccess
GO
-- line 114
CREATE TABLE dbo.items (id int IDENTITY PRIMARY KEY, name nvarchar(40) NOT NULL DEFAULT 'x', price decimal(10,2), at datetime2(3));
         INSERT INTO dbo.items (name, price, at) VALUES ('a', 1.5, '2024-01-31 13:45:00'), ('b', 2, NULL), ('c', NULL, NULL);
         GO
         CREATE VIEW dbo.v_items AS SELECT id, name FROM dbo.items
         GO
         CREATE PROCEDURE dbo.noop AS SELECT 1
         GO
         CREATE FUNCTION dbo.add_one(@x int) RETURNS int AS BEGIN RETURN @x + 1 END
         GO
         CREATE TRIGGER dbo.items_trg ON dbo.items AFTER INSERT AS SET NOCOUNT ON
GO
-- line 190
SELECT 1
GO
-- line 193
SELECT * FROM dbo.items
GO
-- line 210
SELECT 1
GO
-- line 213
DELETE FROM dbo.items
GO
-- line 232
SELECT 1
GO
-- line 239
ALTER DATABASE dbine_t SET SINGLE_USER WITH ROLLBACK IMMEDIATE
GO
DROP DATABASE dbine_t
GO
-- line 269
IF DB_ID('dbine_test_plans') IS NOT NULL BEGIN ALTER DATABASE [dbine_test_plans] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE [dbine_test_plans]; END
GO
-- line 273
CREATE DATABASE [dbine_test_plans]
GO
-- line 279
CREATE TABLE dbo.clientes (id int PRIMARY KEY, ciudad nvarchar(40) NOT NULL);
         CREATE TABLE dbo.pedidos (id int PRIMARY KEY, cliente_id int NOT NULL REFERENCES dbo.clientes(id),
           estado varchar(20) NOT NULL, fecha date NOT NULL, total decimal(12, 2) NOT NULL);
         INSERT dbo.clientes VALUES (1, N'Rosario'), (2, N'Córdoba'), (3, N'Mendoza');
         INSERT dbo.pedidos VALUES (1, 1, 'pagado', '2026-02-01', 100), (2, 1, 'pagado', '2026-03-01', 50),
           (3, 2, 'pagado', '2026-02-15', 70), (4, 3, 'pendiente', '2026-04-01', 20), (5, 2, 'pagado', '2025-12-31', 10);
         CREATE TABLE dbo.plan_probe(id int); INSERT dbo.plan_probe VALUES (1);
GO
-- line 289
select c.ciudad, count(*) n, sum(p.total) total from pedidos p join clientes c on c.id = p.cliente_id where p.estado = 'pagado' and p.fecha >= '2026-01-01' group by c.ciudad order by total desc;
delete from dbo.plan_probe;
GO
-- line 300
select count(*) from dbo.plan_probe
GO
-- line 335
select count(*) from dbo.plan_probe
GO
-- line 345
select 1 as uno
GO
-- line 447
SELECT COUNT(*) FROM sys.objects
GO
-- line 493
create database
GO
-- line 503
CREATE TABLE dbo.clientes (id int IDENTITY PRIMARY KEY, nombre nvarchar(40) NOT NULL DEFAULT 'x');
         CREATE TABLE dbo.pedidos (id int IDENTITY PRIMARY KEY, cliente_id int NOT NULL REFERENCES dbo.clientes (id), total decimal(10,2));
         CREATE INDEX ix_pedidos_cliente ON dbo.pedidos (cliente_id);
         INSERT INTO dbo.clientes (nombre) VALUES ('a'), ('b');
         INSERT INTO dbo.pedidos (cliente_id, total) VALUES (1, 10.5), (2, 3);
         GO
         CREATE VIEW dbo.v_pedidos AS SELECT id, total FROM dbo.pedidos
         GO
         CREATE PROCEDURE dbo.noop AS SELECT 1
GO
-- line 543
SELECT c.nombre, SUM(p.total) FROM dbo.pedidos p JOIN dbo.clientes c ON c.id = p.cliente_id GROUP BY c.nombre
GO
-- line 563
SELECT 1 AS uno
GO
-- line 582
drop database
GO
-- line 603
create database
GO
-- line 618
SELECT CAST(pg_catalog.pg_sleep(0.6) AS varchar(10)) AS FMT_marker_slow
GO
-- line 622
SELECT 1 AS FMT_marker_fast
GO
-- line 623
SELECT 1/0 AS FMT_marker_failed
GO
-- line 686
SELECT name FROM sys.server_event_sessions WHERE name LIKE 'dbine[_]profiler[_]%'
GO
-- line 697
drop database
GO

-- source: crates/drivers/sqlserver/tests/lineage_graph.rs
-- line 91
CREATE DATABASE dbine_test_lg
GO
-- line 92
CREATE DATABASE dbine_test_lg_b
GO
-- line 95
CREATE TABLE dbine_test_lg_b.dbo.archivo (id int)
GO
-- line 110
CREATE TABLE dbo.clientes (id int PRIMARY KEY)
GO
-- line 111
CREATE TABLE dbo.pedidos (id int PRIMARY KEY, cliente_id int CONSTRAINT FK_lg_ped_cli REFERENCES dbo.clientes(id))
GO
-- line 112
CREATE TABLE dbo.aislada (id int)
GO
-- line 113
CREATE FUNCTION dbo.fn_lg_tope() RETURNS int AS BEGIN RETURN 100 END
GO
-- line 114
CREATE TABLE dbo.limites (id int, tope int CONSTRAINT CK_lg_tope CHECK (tope < dbo.fn_lg_tope()))
GO
-- line 115
CREATE VIEW dbo.v_lg_ventas AS SELECT p.id, c.id AS cid FROM dbo.pedidos p JOIN dbo.clientes c ON c.id = p.cliente_id
GO
-- line 116
CREATE PROCEDURE dbo.sp_lg_reporte AS SELECT * FROM dbo.v_lg_ventas
GO
-- line 117
CREATE PROCEDURE dbo.sp_lg_otra_base AS SELECT * FROM dbine_test_lg_b.dbo.archivo
GO
-- line 118
CREATE TRIGGER dbo.tr_lg_pedidos ON dbo.pedidos AFTER INSERT AS SELECT 1
GO
-- line 120
CREATE PROCEDURE dbo.sp_lg_tardia AS SELECT * FROM dbo.tabla_tardia
GO
-- line 121
CREATE TABLE dbo.tabla_tardia (id int)
GO

-- source: crates/drivers/sqlserver/tests/lineage_jobs.rs
-- line 85
CREATE DATABASE dbine_test_lj
GO
-- line 98
CREATE TABLE dbo.ventas (id int)
GO
-- line 99
CREATE VIEW dbo.v_lj AS SELECT id FROM dbo.ventas
GO
-- line 100
CREATE PROCEDURE dbo.sp_lj_carga AS SELECT id FROM dbo.v_lj
GO

-- source: crates/drivers/sqlserver/tests/objects_page.rs
-- line 188
CREATE VIEW Big.FMT_name AS SELECT FMT_i AS n;
GO
GO
-- line 193
CREATE SCHEMA Sales;
GO
CREATE SCHEMA [Ünïcode];
GO
CREATE SCHEMA [a b];
GO
CREATE SCHEMA Big;
GO
CREATE TABLE dbo.Orders (id int PRIMARY KEY, total int DEFAULT 0);
CREATE TABLE Sales.Orders (id int PRIMARY KEY, order_id int REFERENCES dbo.Orders (id));
CREATE TABLE dbo.[Éclair] (id int);
CREATE TABLE dbo.eclair2 (id int);
CREATE TABLE dbo._t (id int);
CREATE TABLE dbo.[t-1] (id int);
CREATE TABLE dbo.[100%] (id int);
CREATE TABLE dbo.[ñandú] (id int);
CREATE TABLE dbo.[a[b] (id int);
CREATE TABLE [Ünïcode].Zeta (id int);
CREATE TABLE [a b].[x y] (id int);
CREATE TABLE dbo.Dup (id int);
CREATE TYPE dbo.Dup FROM int;
CREATE TYPE dbo.Phone FROM varchar(20) NOT NULL;
CREATE TYPE Sales.OrderRows AS TABLE (id int);
GO
CREATE VIEW dbo.v_orders AS SELECT id FROM dbo.Orders;
GO
CREATE PROCEDURE dbo.p_one AS SELECT 1;
GO
CREATE PROCEDURE Sales.P_Two AS SELECT 2;
GO
CREATE FUNCTION dbo.f_scalar() RETURNS int AS BEGIN RETURN 1 END;
GO
CREATE FUNCTION dbo.f_inline() RETURNS TABLE AS RETURN SELECT 1 AS one;
GO
CREATE FUNCTION Sales.F_Multi() RETURNS @t TABLE (a int) AS BEGIN INSERT @t VALUES (1); RETURN END;
GO
CREATE TRIGGER dbo.tr_orders ON dbo.Orders AFTER INSERT AS SELECT 1;
GO
CREATE SEQUENCE dbo.seq_a;
CREATE SEQUENCE Sales.Seq_B;
CREATE SYNONYM dbo.syn_orders FOR dbo.Orders;
CREATE FULLTEXT CATALOG Cat_A;
CREATE FULLTEXT STOPLIST cat_a;
CREATE FULLTEXT STOPLIST zz_stop;
GO
GO
-- line 243
CREATE SCHEMA sales;
GO
CREATE TABLE dbo.orders (id int);
CREATE TABLE sales.orders (id int);
GO
CREATE VIEW dbo.V_ORDERS AS SELECT 0 AS n;
GO
-- line 266
CREATE DATABASE [dbine_page_bbf]FMT_collate
GO
-- line 274
CREATE SCHEMA Sales;
GO
CREATE SCHEMA [Ünïcode];
GO
CREATE SCHEMA [a b];
GO
CREATE SCHEMA Big;
GO
CREATE TABLE dbo.Orders (id int PRIMARY KEY, total int DEFAULT 0);
CREATE TABLE Sales.Orders (id int PRIMARY KEY, order_id int REFERENCES dbo.Orders (id));
CREATE TABLE dbo.[Éclair] (id int);
CREATE TABLE dbo.eclair2 (id int);
CREATE TABLE dbo._t (id int);
CREATE TABLE dbo.[t-1] (id int);
CREATE TABLE dbo.[100%] (id int);
CREATE TABLE dbo.[ñandú] (id int);
CREATE TABLE dbo.[a[b] (id int);
CREATE TABLE [Ünïcode].Zeta (id int);
CREATE TABLE [a b].[x y] (id int);
CREATE TABLE dbo.Dup (id int);
CREATE TYPE dbo.Dup FROM int;
CREATE TYPE dbo.Phone FROM varchar(20) NOT NULL;
CREATE TYPE Sales.OrderRows AS TABLE (id int);
GO
CREATE VIEW dbo.v_orders AS SELECT id FROM dbo.Orders;
GO
CREATE PROCEDURE dbo.p_one AS SELECT 1;
GO
CREATE PROCEDURE Sales.P_Two AS SELECT 2;
GO
CREATE FUNCTION dbo.f_scalar() RETURNS int AS BEGIN RETURN 1 END;
GO
CREATE FUNCTION dbo.f_inline() RETURNS TABLE AS RETURN SELECT 1 AS one;
GO
CREATE FUNCTION Sales.F_Multi() RETURNS @t TABLE (a int) AS BEGIN INSERT @t VALUES (1); RETURN END;
GO
CREATE TRIGGER dbo.tr_orders ON dbo.Orders AFTER INSERT AS SELECT 1;
GO
CREATE SEQUENCE dbo.seq_a;
CREATE SEQUENCE Sales.Seq_B;
CREATE SYNONYM dbo.syn_orders FOR dbo.Orders;
CREATE FULLTEXT CATALOG Cat_A;
CREATE FULLTEXT STOPLIST cat_a;
CREATE FULLTEXT STOPLIST zz_stop;
GO
FMT_x
GO
-- line 349
CREATE SCHEMA Sales;
GO
CREATE SCHEMA Big;
GO
CREATE TABLE dbo.Orders (id int PRIMARY KEY, total int DEFAULT 0);
CREATE TABLE Sales.Orders (id int PRIMARY KEY);
CREATE TABLE dbo.[Éclair] (id int);
CREATE TABLE dbo.eclair2 (id int);
CREATE TABLE dbo._t (id int);
CREATE TABLE dbo.[t-1] (id int);
CREATE TABLE dbo.[ñandú] (id int);
CREATE TYPE dbo.Phone FROM varchar(20) NOT NULL;
CREATE TYPE Sales.OrderRows AS TABLE (id int);
GO
CREATE VIEW dbo.v_orders AS SELECT id FROM dbo.Orders;
GO
CREATE PROCEDURE dbo.p_one AS SELECT 1;
GO
CREATE PROCEDURE Sales.P_Two AS SELECT 2;
GO
CREATE FUNCTION dbo.f_scalar() RETURNS int AS BEGIN RETURN 1 END;
GO
CREATE FUNCTION dbo.f_inline() RETURNS TABLE AS RETURN SELECT 1 AS one;
GO
CREATE TRIGGER dbo.tr_orders ON dbo.Orders AFTER INSERT AS SELECT 1;
GO
GO
-- line 401
create database
GO
-- line 404
CREATE SCHEMA Sales;
GO
CREATE SCHEMA Big;
GO
CREATE TABLE dbo.Orders (id int PRIMARY KEY, total int DEFAULT 0);
CREATE TABLE Sales.Orders (id int PRIMARY KEY);
CREATE TABLE dbo.[Éclair] (id int);
CREATE TABLE dbo.eclair2 (id int);
CREATE TABLE dbo._t (id int);
CREATE TABLE dbo.[t-1] (id int);
CREATE TABLE dbo.[ñandú] (id int);
CREATE TYPE dbo.Phone FROM varchar(20) NOT NULL;
CREATE TYPE Sales.OrderRows AS TABLE (id int);
GO
CREATE VIEW dbo.v_orders AS SELECT id FROM dbo.Orders;
GO
CREATE PROCEDURE dbo.p_one AS SELECT 1;
GO
CREATE PROCEDURE Sales.P_Two AS SELECT 2;
GO
CREATE FUNCTION dbo.f_scalar() RETURNS int AS BEGIN RETURN 1 END;
GO
CREATE FUNCTION dbo.f_inline() RETURNS TABLE AS RETURN SELECT 1 AS one;
GO
CREATE TRIGGER dbo.tr_orders ON dbo.Orders AFTER INSERT AS SELECT 1;
GO
FMT_x
GO

-- source: crates/drivers/sqlserver/tests/permissions.rs
-- line 124
ALTER DATABASE dbine_perm SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE dbine_perm; DROP LOGIN dbine_perm_ana; DROP LOGIN dbine_perm_bea;
GO

-- source: crates/drivers/sqlserver/tests/read_only.rs
-- line 58
INSERT INTO dbo.ro_canary VALUES (1)
GO

-- source: crates/drivers/sqlserver/tests/references.rs
-- line 147
CREATE DATABASE [FMT_db]
             GO
             CREATE DATABASE [FMT_other]
             GO
             CREATE TABLE [FMT_other].dbo.Remota (id int)
             GO
             EXEC sp_addlinkedserver @server = N'FMT_lnk', @srvproduct = N'', @provider = N'MSOLEDBSQL', @datasrc = N'localhost'
             GO
             CREATE LOGIN [FMT_low] WITH PASSWORD = N'Pw_12345!low', CHECK_POLICY = OFF
GO
-- line 163
CREATE SCHEMA ventas
             GO
             CREATE TABLE dbo.Clientes (id int PRIMARY KEY, nombre nvarchar(50))
             GO
             CREATE TABLE ventas.Clientes (id int PRIMARY KEY)
             GO
             CREATE SEQUENCE dbo.seq
             GO
             CREATE TYPE dbo.Ids AS TABLE (id int)
             GO
             CREATE FUNCTION dbo.f_ok(@x int) RETURNS bit AS BEGIN RETURN CASE WHEN @x > 0 THEN 1 ELSE 0 END END
             GO
             CREATE TABLE dbo.Pedidos (
               id int PRIMARY KEY,
               cliente_id int CONSTRAINT FK_Pedidos_Clientes REFERENCES dbo.Clientes (id),
               q int CONSTRAINT CK_q CHECK (dbo.f_ok(q) = 1),
               total AS dbo.f_ok(q))
             GO
             CREATE VIEW dbo.vPedidos AS
               SELECT c.nombre, p.q
                 FROM dbo.Clientes c
                 JOIN dbo.Pedidos p ON p.cliente_id = c.id
             GO
             CREATE PROCEDURE dbo.pUsa @ids dbo.Ids READONLY AS
               SELECT * FROM dbo.vPedidos;
               SELECT * FROM dbo.Clientes WHERE id IN (SELECT id FROM @ids);
               SELECT NEXT VALUE FOR dbo.seq;
               SELECT * FROM [FMT_other].dbo.Remota;
               SELECT * FROM [FMT_lnk].[FMT_other].dbo.Remota;
               SELECT dbo.f_ok(1);
               SELECT * FROM dbo.Tarde;
               SELECT * FROM dbo.NoExiste;
               SELECT * FROM #tmp;
             GO
             CREATE TABLE dbo.Tarde (id int)
             GO
             CREATE TRIGGER dbo.trPedidos ON dbo.Pedidos AFTER INSERT AS SELECT COUNT(*) FROM ventas.Clientes
             GO
             CREATE SYNONYM dbo.sRemota FOR [FMT_other].dbo.Remota
             GO
             CREATE SYNONYM dbo.sClientes FOR dbo.Clientes
             GO
             CREATE USER [FMT_low] FOR LOGIN [FMT_low]
             GO
             GRANT VIEW DEFINITION ON SCHEMA::dbo TO [FMT_low]
GO
-- line 441
create database
GO
-- line 446
CREATE TABLE dbo.Clientes (id int PRIMARY KEY, nombre nvarchar(50))
             GO
             CREATE TABLE dbo.Pedidos (id int PRIMARY KEY, cliente_id int CONSTRAINT FK_Pedidos_Clientes REFERENCES dbo.Clientes (id))
             GO
             CREATE VIEW dbo.vPedidos AS SELECT c.nombre FROM dbo.Clientes c JOIN dbo.Pedidos p ON p.cliente_id = c.id
             GO
             CREATE PROCEDURE dbo.pUsa AS SELECT * FROM dbo.vPedidos
GO

-- source: crates/drivers/sqlserver/tests/rename.rs
-- line 202
CREATE TABLE dbo.T (id int PRIMARY KEY, pepe int CONSTRAINT CK_pepe CHECK (pepe > 0), otra int)
GO
ALTER TABLE dbo.T ADD CONSTRAINT CK_tabla CHECK (pepe < 1000 OR otra IS NULL)
GO
CREATE INDEX IX_pepe ON dbo.T (pepe)
GO
CREATE TABLE dbo.T2 (id int PRIMARY KEY, t_id int CONSTRAINT FK_T2_T REFERENCES dbo.T (id))
GO
CREATE TABLE dbo.O (id int PRIMARY KEY, pepe int)
GO
INSERT INTO dbo.T (id, pepe, otra) VALUES (1, 10, 5), (2, 20, NULL)
GO
CREATE VIEW dbo.V AS SELECT id, pepe FROM dbo.T
GO
CREATE VIEW dbo.VB WITH SCHEMABINDING AS SELECT id, pepe FROM dbo.T
GO
CREATE PROCEDURE dbo.P AS SELECT pepe FROM dbo.T WHERE pepe > 0
GO
CREATE PROCEDURE dbo.PD AS EXEC ('SELECT pepe FROM dbo.T')
GO
CREATE PROCEDURE dbo.PO AS SELECT pepe FROM dbo.O
GO
CREATE TRIGGER dbo.TR ON dbo.T AFTER UPDATE AS SELECT 1 AS x WHERE 1 = 0
GO
-- line 237
create database
GO
-- line 299
CREATE OR ALTER keeps the grants
GO
-- line 313
CREATE PROCEDURE dbo.PO AS SELECT pepe FROM dbo.O
GO

-- source: crates/drivers/sqlserver/tests/rename_database.rs
-- line 93
CREATE TABLE dbo.t (id int PRIMARY KEY, name nvarchar(20))
GO
-- line 97
INSERT INTO dbo.t VALUES (1, N'uno')
GO

-- source: crates/drivers/sqlserver/tests/scheduler.rs
-- line 264
CREATE LOGIN [{LOGIN}] WITH PASSWORD = N'{PASSWORD}', CHECK_POLICY = OFF;
                 CREATE CREDENTIAL [{CRED}] WITH IDENTITY = N'{LOGIN}', SECRET = N'{PASSWORD}';
GO
-- line 1013
CREATE LOGIN [dbine_test_sched_user] WITH PASSWORD = N'Pw_12345!sched', CHECK_POLICY = OFF;
                 EXEC msdb.sys.sp_executesql N'CREATE USER [dbine_test_sched_user] FOR LOGIN [dbine_test_sched_user]; ALTER ROLE SQLAgentReaderRole ADD MEMBER [dbine_test_sched_user];';
                 EXEC msdb.dbo.sp_add_operator @name = N'dbine_test_sched_op', @email_address = N'x@example.com';
                 EXEC msdb.dbo.sp_add_job @job_name = N'dbine_test_sched_job_b';
                 EXEC msdb.dbo.sp_add_jobstep @job_name = N'dbine_test_sched_job_b', @step_name = N'sa step', @command = N'SELECT 1';
                 EXEC msdb.dbo.sp_add_schedule @schedule_name = N'dbine_test_sched_sa_own', @freq_type = 4, @freq_interval = 1;
GO
-- line 1183
CREATE LOGIN [dbine_test_sched_user] WITH PASSWORD = N'Pw_12345!sched', CHECK_POLICY = OFF;
                 EXEC msdb.sys.sp_executesql N'CREATE USER [dbine_test_sched_user] FOR LOGIN [dbine_test_sched_user]; ALTER ROLE SQLAgentReaderRole ADD MEMBER [dbine_test_sched_user];';
GO

-- source: crates/drivers/sqlserver/tests/schema.rs
-- line 38
CREATE SCHEMA ventas
GO
CREATE TABLE ventas.clientes (
    id int IDENTITY(1,1) CONSTRAINT PK_clientes PRIMARY KEY,
    email nvarchar(120) NOT NULL,
    nombre nvarchar(50) NOT NULL DEFAULT N'sin nombre',
    alta datetime2(3) NOT NULL DEFAULT SYSDATETIME()
);
CREATE TABLE ventas.pedidos (
    id bigint IDENTITY(1,1) CONSTRAINT PK_pedidos PRIMARY KEY,
    cliente_id int NOT NULL CONSTRAINT FK_pedidos_clientes REFERENCES ventas.clientes (id) ON DELETE CASCADE,
    estado varchar(20) NULL,
    total decimal(18,2) NOT NULL DEFAULT 0,
    doble AS (total * 2)
);
CREATE TABLE ventas.items (
    pedido_id bigint NOT NULL,
    linea int NOT NULL,
    cliente_id int NULL,
    producto nvarchar(max) NULL,
    CONSTRAINT PK_items PRIMARY KEY (pedido_id, linea),
    CONSTRAINT FK_items_pedidos FOREIGN KEY (pedido_id) REFERENCES ventas.pedidos (id) ON DELETE CASCADE,
    CONSTRAINT FK_items_clientes FOREIGN KEY (cliente_id) REFERENCES ventas.clientes (id)
);
CREATE UNIQUE INDEX UX_clientes_email ON ventas.clientes (email);
CREATE INDEX IX_pedidos_estado ON ventas.pedidos (estado, total) WHERE estado IS NOT NULL;
EXEC sys.sp_addextendedproperty N'MS_Description', N'Clientes de la tienda', N'SCHEMA', N'ventas', N'TABLE', N'clientes';
EXEC sys.sp_addextendedproperty N'MS_Description', N'Correo único', N'SCHEMA', N'ventas', N'TABLE', N'clientes', N'COLUMN', N'email';
GO
-- line 134
CREATE SCHEMA ventas
GO

-- source: crates/drivers/sqlserver/tests/search.rs
-- line 53
CREATE TABLE dbo.Ventas (id int PRIMARY KEY, total money)
GO
-- line 56
CREATE TABLE dbo.VentasHist (id int)
GO
-- line 59
CREATE VIEW dbo.v_ventas AS
SELECT id, total
FROM dbo.Ventas
GO
-- line 62
CREATE PROCEDURE dbo.p_total AS
BEGIN
  SELECT SUM(total) FROM dbo.Ventas;
  SELECT 1 FROM dbo.VentasHist;
END
GO
-- line 65
CREATE FUNCTION dbo.f_uno() RETURNS int AS BEGIN RETURN 1 END
GO
-- line 68
CREATE SYNONYM dbo.s_ventas FOR dbo.Ventas
GO
-- line 69
CREATE SEQUENCE dbo.seq_ventas START WITH 100
GO
-- line 70
CREATE TRIGGER dbo.t_ventas ON dbo.Ventas AFTER INSERT AS
UPDATE dbo.Ventas SET total = 0 WHERE 1 = 0
GO

-- source: crates/drivers/sqlserver/tests/security.rs
-- line 50
CREATE TABLE dbo.facturas (id int PRIMARY KEY, total money);
GO
-- line 209
ALTER DATABASE dbine_sec SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE dbine_sec; DROP LOGIN dbine_ana;
GO
-- line 242
CREATE DATABASE dbine_sec;
GO
-- line 246
CREATE TABLE dbo.facturas (id int PRIMARY KEY, total money);
         GO
         CREATE PROCEDURE dbo.cerrar AS SELECT 1
         GO
         CREATE SCHEMA ventas
         GO
         CREATE TABLE ventas.pedidos (id int)
GO
-- line 555
CREATE USER dbine_dueno WITHOUT LOGIN; CREATE ROLE lectores; CREATE USER dbine_creador FOR LOGIN dbine_creador;
         GRANT CREATE SCHEMA TO dbine_creador; GRANT IMPERSONATE ON USER::dbine_dueno TO dbine_creador;
         GRANT ALTER ON ROLE::lectores TO dbine_creador; ALTER ROLE db_securityadmin ADD MEMBER dbine_creador;
GO
-- line 646
CREATE TABLE [ven tas].pedidos (id int);
GO
-- line 673
ALTER DATABASE dbine_sch SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE dbine_sch; DROP LOGIN dbine_creador;
GO
-- line 714
CREATE LOGIN FMT_login WITH PASSWORD = 'Pw_12345!x';
GO
-- line 718
CREATE DATABASE dbine_sch;
GO
-- line 720
CREATE USER dbine_dueno FOR LOGIN dbine_dueno;
GO
-- line 723
CREATE USER dbine_creador FOR LOGIN dbine_creador;
GO
-- line 726
CREATE ROLE lectores;
GO
-- line 727
ALTER ROLE db_ddladmin ADD MEMBER dbine_creador;
GO
-- line 730
ALTER ROLE db_securityadmin ADD MEMBER dbine_creador;
GO
-- line 781
CREATE TABLE ventas.pedidos (id int);
GO
-- line 869
CREATE LOGIN FMT_x WITH PASSWORD = N'Pw_12345!x';
GO
-- line 872
CREATE DATABASE dbine_map;
GO
-- line 874
CREATE SCHEMA ventas;
GO
-- line 998
CREATE USER dbine_mon WITHOUT LOGIN;
GO
-- line 1015
ALTER DATABASE dbine_priv SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE dbine_priv;
GO

-- source: crates/drivers/sqlserver/tests/sort.rs
-- line 85
CREATE TABLE dbo.dbine_sort (id int PRIMARY KEY, [Grupo Mixto] nvarchar(10), [Valor] int)
GO
-- line 88
INSERT INTO dbo.dbine_sort VALUES (1, 'b', 10), (2, 'a', 5), (3, 'b', 30), (4, 'a', 20), (5, 'c', 1), (6, 'a', 15)
GO

-- source: crates/drivers/sqlserver/tests/spatial.rs
-- line 64
CREATE TABLE #zonas (id int, nombre nvarchar(40), lugar geography, zona geometry, area geography, h hierarchyid)
GO
-- line 68
INSERT INTO #zonas VALUES (1, N'Obelisco', geography::Point(-34.6037, -58.3816, 4326), geometry::STGeomFromText('POLYGON((FMT_r))', 4326), geography::STGeomFromText('POLYGON((FMT_r))', 4326), hierarchyid::Parse('/1/2/'))
GO

-- source: crates/drivers/sqlserver/tests/stats.rs
-- line 81
CREATE TABLE dbo.clientes (id int PRIMARY KEY, nombre nvarchar(20))
GO
-- line 82
INSERT INTO dbo.clientes SELECT TOP (1000) ROW_NUMBER() OVER (ORDER BY (SELECT NULL)), N'c' FROM sys.all_columns a CROSS JOIN sys.all_columns b
GO
-- line 83
CREATE TABLE dbo.montones (id int)
GO
-- line 84
INSERT INTO dbo.montones SELECT TOP (250) 1 FROM sys.all_columns
GO
-- line 85
CREATE VIEW dbo.v_clientes WITH SCHEMABINDING AS SELECT id, nombre FROM dbo.clientes WHERE id <= 300
GO
-- line 86
CREATE UNIQUE CLUSTERED INDEX ix_v ON dbo.v_clientes (id)
GO
-- line 87
CREATE VIEW dbo.v_simple AS SELECT id FROM dbo.clientes
GO
-- line 88
CREATE PROCEDURE dbo.limpiar AS SELECT 1
GO
-- line 89
CREATE FUNCTION dbo.doble(@x int) RETURNS int AS BEGIN RETURN @x * 2 END
GO
-- line 90
CREATE TRIGGER dbo.tg_clientes ON dbo.clientes AFTER INSERT AS SELECT 1 WHERE 1 = 0
GO
-- line 91
CREATE SEQUENCE dbo.seq_pedidos
GO
-- line 92
CREATE SYNONYM dbo.sin_clientes FOR dbo.clientes
GO
-- line 93
CREATE TYPE dbo.codigo FROM nvarchar(10)
GO
-- line 158
CREATE USER lector WITHOUT LOGIN
GO

-- source: crates/drivers/sqlserver/tests/transfer.rs
-- line 303
CREATE TABLE dbo.[FMT_name] (FMT_x, c_calc AS (CAST(c_int AS bigint) * 2), c_rv rowversion)
GO
-- line 516
CREATE TABLE dbo.small (id int IDENTITY PRIMARY KEY, c_int int NOT NULL)
GO
-- line 583
CREATE TABLE dbo.mixed (id int IDENTITY PRIMARY KEY, a int NOT NULL, b bigint NULL, c nvarchar(50) NOT NULL, d varchar(100) NULL,
    e decimal(18,4) NULL, f datetime2(3) NOT NULL, g float NULL, h bit NOT NULL, i uniqueidentifier NULL, j date NULL, k money NULL)
GO
-- line 628
CREATE TABLE dbo.FMT_t (id int IDENTITY PRIMARY KEY, a int NOT NULL, b bigint NULL, c nvarchar(50) NOT NULL, d varchar(100) NULL,
    e decimal(18,4) NULL, f datetime2(3) NOT NULL, g float NULL, h bit NOT NULL, i uniqueidentifier NULL, j date NULL, k money NULL)
GO
-- line 664
CREATE TABLE dbo.m_server (id int IDENTITY PRIMARY KEY, a int NOT NULL, b bigint NULL, c nvarchar(50) NOT NULL, d varchar(100) NULL,
    e decimal(18,4) NULL, f datetime2(3) NOT NULL, g float NULL, h bit NOT NULL, i uniqueidentifier NULL, j date NULL, k money NULL)
GO
-- line 705
CREATE TABLE dbo.m_mem (id int IDENTITY PRIMARY KEY, a int NOT NULL, b bigint NULL, c nvarchar(50) NOT NULL, d varchar(100) NULL,
    e decimal(18,4) NULL, f datetime2(3) NOT NULL, g float NULL, h bit NOT NULL, i uniqueidentifier NULL, j date NULL, k money NULL)
GO
-- line 724
ALTER DATABASE [FMT_db] SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE [FMT_db]
GO
-- line 798
CREATE TABLE dbo.dup (id int NOT NULL PRIMARY KEY, v varchar(20) NOT NULL);
         WITH n AS (SELECT TOP (40000) ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS i FROM sys.all_objects a CROSS JOIN sys.all_objects b)
         INSERT INTO dbo.dup (id, v) SELECT CAST(i AS int), CONCAT('fila ', i) FROM n
GO
-- line 803
CREATE TABLE dbo.dup (id int NOT NULL PRIMARY KEY, v varchar(20) NOT NULL); INSERT INTO dbo.dup VALUES (5, 'ya estaba')
GO
-- line 863
CREATE TABLE dbo.dec38 (id int NOT NULL PRIMARY KEY, d decimal(38,38) NULL)
GO
-- line 867
INSERT INTO dbo.dec38 SELECT id, CAST(v AS decimal(38,38)) FROM (VALUES (1, '0.12345678901234567890123456789012345678'),
         (2, '-0.99999999999999999999999999999999999999'), (3, '0.00000000000000000000000000000000000001'), (4, '0'), (5, NULL)) x(id, v)
GO

-- source: crates/drivers/sqlserver/tests/vector_search.rs
-- line 252
CREATE DATABASE [dbine_e2e_vsearch]
GO
-- line 261
ALTER DATABASE SCOPED CONFIGURATION SET PREVIEW_FEATURES = ON
GO
-- line 266
CREATE TABLE dbo.items (id int PRIMARY KEY, cat nvarchar(10), v vector(3), h vector(3, float16))
GO
-- line 271
INSERT INTO dbo.items (id, cat, v, h) VALUES (1, N'a', N'[1,0,0]', N'[1,0,0]'), (2, N'b', N'[0,1,0]', N'[0,1,0]'), (3, N'a', N'[0.9,0.1,0]', N'[0.9,0.1,0]')
GO
-- line 291
CREATE VECTOR INDEX ix_items_v ON dbo.items (v) WITH (METRIC = 'cosine', TYPE = 'DiskANN')
GO
-- line 296
CREATE VECTOR INDEX ix_items_h ON dbo.items (h) WITH (METRIC = 'euclidean', TYPE = 'DiskANN')
GO
-- line 320
ALTER DATABASE SCOPED CONFIGURATION SET PREVIEW_FEATURES = OFF
GO

-- source: crates/drivers/sqlserver/tests/vectors.rs
-- line 109
CREATE DATABASE [FMT_db]
GO
-- line 336
CREATE TABLE #t (id int, v vector(3))
GO
-- line 365
ALTER DATABASE SCOPED CONFIGURATION SET PREVIEW_FEATURES = ON
GO
-- line 711
CREATE TABLE dbo.halves (id int PRIMARY KEY, h vector(3, float16), f vector(2))
GO
-- line 859
ALTER DATABASE SCOPED CONFIGURATION SET PREVIEW_FEATURES = ON
GO

-- source: crates/drivers/sqlserver/tests/view_definition.rs
-- line 65
CREATE DATABASE dbine_viewdef; CREATE DATABASE dbine_viewdef_c; CREATE LOGIN dbine_viewdef_user WITH PASSWORD = 'Pw_viewdef_123!', CHECK_POLICY = OFF;
GO


-- source: valid SQL the parser doesn't read (review of the syntax check)
DELETE TOP (10) FROM t
GO
SELECT NEXT VALUE FOR seq
GO
SELECT * FROM t1 INNER HASH JOIN t2 ON t1.id = t2.id
GO
SELECT * FROM t1 LEFT LOOP JOIN t2 ON t1.id = t2.id
GO
SELECT TOP 10 PERCENT * FROM t
GO
SELECT TOP (5) WITH TIES * FROM t ORDER BY a
GO
UPDATE TOP (5) t SET a = 1
GO
INSERT TOP (5) INTO t SELECT * FROM u
GO
SELECT * FROM t OPTION (RECOMPILE)
GO
SELECT * FROM t FOR JSON PATH
GO
SELECT a FROM t FOR XML PATH('')
GO
SELECT * FROM t CROSS APPLY f(t.a) AS x
GO
SELECT * FROM t OUTER APPLY (SELECT TOP 1 * FROM u WHERE u.id = t.id) AS x
GO
SELECT * FROM t PIVOT (SUM(a) FOR b IN ([x], [y])) AS p
GO
SELECT n = 1
GO
INSERT INTO t OUTPUT inserted.id VALUES (1)
GO
DELETE FROM t OUTPUT deleted.* WHERE a = 1
GO
UPDATE t SET a = 1 OUTPUT inserted.a
GO
UPDATE t SET a = u.a FROM t JOIN u ON t.id = u.id
GO
DELETE t FROM t JOIN u ON t.id = u.id
GO
SELECT * FROM t FOR SYSTEM_TIME AS OF '2020-01-01'
GO
SELECT CONVERT(varchar(10), d, 120), TRY_CAST(a AS int) FROM t
GO
SELECT IIF(a > 1, 1, 0), CHOOSE(1, 'a', 'b') FROM t
GO
SELECT STRING_AGG(a, ',') WITHIN GROUP (ORDER BY a) FROM t
GO
SELECT * FROM t TABLESAMPLE (10 PERCENT)
GO
SELECT a FROM t ORDER BY a OFFSET 0 ROWS
GO
SELECT CAST(a AS nvarchar(max)), N'x' FROM [dbo].[t]
GO
SELECT a FROM t GROUP BY ROLLUP (a)
GO
SELECT d AT TIME ZONE 'UTC' FROM t
GO
SELECT * INTO #tmp FROM t
GO
SELECT DISTINCT TOP 5 a FROM t
GO
WITH XMLNAMESPACES ('uri' AS ns) SELECT 1 AS [ns:a] FOR XML RAW
GO
